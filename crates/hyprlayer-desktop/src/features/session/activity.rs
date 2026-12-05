//! `activityStatus.ts` and `ActivityBar.tsx`: one line above the composer on what the agent is
//! doing now, for any harness.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, FontStyle, FontWeight, HighlightStyle, Hsla, IntoElement, ParentElement as _,
    Styled as _, StyledText,
};
use hyprlayer_client::session::transcript::{
    has_pending_permission, is_terminal, ItemKind, TranscriptItem,
};
use hyprlayer_core::models::RelaunchReason;
use hyprlayer_core::{Harness, SessionState};
use hyprlayer_ui::brand::hyprlayer_mark;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde::Serialize;
use serde_json::Value;

use super::background::{self, Kind, Task};
use super::rows::is_top_level;
use super::store::{is_busy, SessionEntry};
use super::sync::TurnAuthor;
use super::tools::{
    base_name, display_name, file_path, is_hidden, parse_input, subagent_type, summary, Naming,
};
use crate::format;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Work,
    Wait,
    Quiet,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub label: String,
    pub detail: Option<String>,
    pub tone: Tone,
    pub since: Option<f64>,
    /// Other foreground calls still open alongside the one named.
    pub more: usize,
    /// The label is a verb and the detail its object, so no separator between them.
    pub inline: bool,
    /// `recap:`, for a turn that ended out of view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recap: Option<String>,
}

impl Activity {
    fn new(tone: Tone, label: impl Into<String>, since: Option<f64>) -> Self {
        Self {
            label: label.into(),
            detail: None,
            tone,
            since,
            more: 0,
            inline: false,
            recap: None,
        }
    }

    fn detail(self, detail: Option<String>) -> Self {
        Self {
            detail: detail.filter(|d| !d.is_empty()),
            ..self
        }
    }
}

fn work(label: impl Into<String>, since: Option<f64>) -> Activity {
    Activity::new(Tone::Work, label, since)
}

fn quiet(label: impl Into<String>, since: Option<f64>) -> Activity {
    Activity::new(Tone::Quiet, label, since)
}

const VERBS: [(&str, &str); 13] = [
    ("Read", "Reading"),
    ("Write", "Writing"),
    ("Edit", "Editing"),
    ("MultiEdit", "Editing"),
    ("NotebookEdit", "Editing"),
    ("Bash", "Running"),
    ("BashOutput", "Reading output"),
    ("Grep", "Searching"),
    ("Glob", "Searching"),
    ("WebFetch", "Fetching"),
    ("WebSearch", "Searching the web"),
    ("Skill", "Using skill"),
    ("Workflow", "Running workflow"),
];

/// Claude Code's turn-end verbs, one per turn.
const DONE_VERBS: [&str; 8] = [
    "Baked",
    "Brewed",
    "Churned",
    "Cogitated",
    "Cooked",
    "Crunched",
    "Sautéed",
    "Worked",
];

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Background agents and workflows still running when the turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending {
    agents: usize,
    workflows: usize,
}

impl Pending {
    fn of(tasks: &[(Task, f64)]) -> Option<Self> {
        let count = |kind| tasks.iter().filter(|(t, _)| t.kind == kind).count();
        let pending = Self {
            agents: count(Kind::Agent),
            workflows: count(Kind::Workflow),
        };
        (pending.agents > 0 || pending.workflows > 0).then_some(pending)
    }

    /// `waitingLabel`.
    fn label(self) -> String {
        let parts: Vec<String> = [
            (self.agents, "background agent", "background agents"),
            (self.workflows, "dynamic workflow", "dynamic workflows"),
        ]
        .into_iter()
        .filter(|(n, ..)| *n > 0)
        .map(|(n, one, many)| plural(n, one, many))
        .collect();
        format!("Waiting for {} to finish", parts.join(" and "))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct LastTurn {
    ms: f64,
    ended_at: f64,
    waiting: Option<Pending>,
}

/// `setEntry`'s `turnSince`, `lastTurn`, `waitSince` and `taskStartedAt`, which `SessionEntry`
/// doesn't keep, so the composer steps one per session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Clock {
    since: Option<f64>,
    last: Option<LastTurn>,
    /// The start of the turn that left background work running.
    wait_since: Option<f64>,
    /// `backgroundTasksFromItems`, each with its first sighting.
    pub tasks: Vec<(Task, f64)>,
    /// `TurnRecap`: a model-written recap and the end of the turn it covers.
    recap: Option<(String, f64)>,
}

impl Clock {
    /// `nextTurn` without a fold's closed turn, and `nextTaskStartedAt`.
    pub fn next(&self, entry: &SessionEntry, now: f64) -> Self {
        let view = &entry.view;
        let tasks: Vec<(Task, f64)> = background::tasks(&view.items)
            .into_iter()
            .map(|task| {
                let seen = self
                    .tasks
                    .iter()
                    .find(|(t, _)| t.tool_use_id == task.tool_use_id);
                (task, seen.map_or(now, |(_, at)| *at))
            })
            .collect();
        let (busy, terminal) = (is_busy(view), is_terminal(view.state));
        let starting = view.state == SessionState::Starting;
        // Harness spawn isn't part of a turn; approval waits are, and so is a reload mid-turn.
        if (busy && !starting) || (self.since.is_some() && starting) {
            return Self {
                since: self.since.or(Some(now)),
                last: None,
                wait_since: self.wait_since,
                tasks,
                recap: None,
            };
        }
        // A respawn or exit drops its background tasks.
        let wait_since = self.wait_since.filter(|_| !terminal && !starting);
        let (last, wait_since) = match (self.since, Pending::of(&tasks)) {
            // A reload loses the wait's start; the follow-up is timed from here.
            (None, Some(waiting)) if wait_since.is_none() && entry.live && !terminal && !busy => {
                let last = LastTurn {
                    ms: 0.,
                    ended_at: now,
                    waiting: Some(waiting),
                };
                (Some(last), Some(now))
            }
            (None, _) => (self.last, wait_since),
            (Some(since), Some(waiting)) => {
                let last = LastTurn {
                    ms: now - since,
                    ended_at: now,
                    waiting: Some(waiting),
                };
                (Some(last), wait_since.or(Some(since)))
            }
            (Some(since), None) => {
                let last = LastTurn {
                    ms: now - wait_since.unwrap_or(since),
                    ended_at: now,
                    waiting: None,
                };
                (Some(last), None)
            }
        };
        Self {
            since: None,
            last,
            wait_since,
            tasks,
            recap: self.recap.clone(),
        }
    }

    /// `recapWanted`: when `next` closed a turn here that left nothing running, its end.
    pub fn recap_wanted(&self, next: &Clock, entry: &SessionEntry) -> Option<f64> {
        let last = next
            .last
            .filter(|last| next.last != self.last && last.waiting.is_none())?;
        (entry.turn_author != TurnAuthor::Other && !is_terminal(entry.view.state))
            .then_some(last.ended_at)
    }

    /// Keeps `text` only while the turn that ended at `ended_at` is still the last one.
    pub fn set_recap(&mut self, text: String, ended_at: f64) -> bool {
        let current = self.last.is_some_and(|last| last.ended_at == ended_at);
        if current {
            self.recap = Some((text, ended_at));
        }
        current
    }
}

pub struct Ctx<'a> {
    pub harness: &'a str,
    pub naming: Naming<'a>,
    /// This tab started or opened a session.
    pub started: bool,
}

/// Set while another device owns the running turn, including its waits.
fn other_device(entry: &SessionEntry) -> Option<String> {
    let sync = entry.sync.as_ref()?;
    let owns = sync
        .working_device
        .as_deref()
        .is_some_and(|d| !d.is_empty())
        || (entry.turn_author == TurnAuthor::Other && is_busy(&entry.view));
    owns.then(|| match sync.device_label() {
        "another device" => "Another device".into(),
        device => device.to_string(),
    })
}

/// `activityStatus`; `None` when idle with no turn to report, or ended.
pub fn status(entry: Option<&SessionEntry>, clock: &Clock, ctx: Ctx) -> Option<Activity> {
    let connecting = || work(format!("Connecting to {}…", ctx.harness), None);
    let Some(entry) = entry else {
        return ctx.started.then(connecting);
    };
    let view = &entry.view;
    if is_terminal(view.state) {
        return None;
    }
    if view.state == SessionState::Starting {
        return Some(connecting());
    }
    let (wait_since, other) = (entry.awaiting_since, other_device(entry));
    if view.pending_question.is_some() {
        return Some(match other {
            Some(device) => quiet(format!("{device} is waiting for an answer"), wait_since),
            None => Activity::new(Tone::Wait, "Waiting for your answer", wait_since),
        });
    }
    if view.state == SessionState::AwaitingPermission || has_pending_permission(view) {
        let tool = view
            .items
            .iter()
            .rev()
            .find_map(|it| match &it.kind {
                ItemKind::Permission {
                    tool_name,
                    decision: None,
                    ..
                } => Some(tool_name.as_str()),
                _ => None,
            })
            .or(view
                .pending_permission
                .as_ref()
                .map(|p| p.tool_name.as_str()));
        return Some(match other {
            Some(device) => quiet(format!("{device} is waiting for approval"), wait_since),
            None => Activity::new(Tone::Wait, "Waiting for approval", wait_since)
                .detail(tool.map(|t| display_name(t, ctx.naming))),
        });
    }
    if let Some(ItemKind::Relaunched {
        reason: Some(RelaunchReason::ProviderSettings),
        ..
    }) = view.items.last().map(|it| &it.kind)
    {
        return Some(work(
            format!("Reloading {} for the new provider settings…", ctx.harness),
            None,
        ));
    }
    if view.compacting {
        return Some(work("Compacting…", clock.since.or(entry.working_since)));
    }
    if let Some(device) = other {
        return Some(work(format!("{device} is working…"), None));
    }
    if view.streaming {
        return Some(streaming(entry, clock, ctx.naming));
    }
    let last = clock.last?;
    // Held until the follow-up turn ends, not until the task does, so it doesn't flash "done".
    // Codex opens no follow-up, so there the wait ends with the task.
    let held = entry.harness != Some(Harness::Codex) || Pending::of(&clock.tasks).is_some();
    if let Some(waiting) = last.waiting.filter(|_| clock.wait_since.is_some() && held) {
        return Some(quiet(waiting.label(), None));
    }
    let shells = clock
        .tasks
        .iter()
        .filter(|(t, _)| t.kind == Kind::Shell)
        .count();
    let running = match shells {
        0 => String::new(),
        n => format!(" · {} still running", plural(n, "shell", "shells")),
    };
    let verb = DONE_VERBS[(last.ended_at as u64 % DONE_VERBS.len() as u64) as usize];
    let done = format!(
        "done {}{running}",
        format::clock_time(last.ended_at, format::Hour::Numeric)
    );
    let recap = (clock.recap.as_ref())
        .filter(|(_, at)| *at == last.ended_at)
        .map(|(text, _)| text.clone());
    Some(Activity {
        recap,
        ..quiet(format!("{verb} for {}", format::elapsed(last.ms)), None).detail(Some(done))
    })
}

/// `streamActivity`: only the current turn, after the last user message, exit or relaunch.
fn streaming(entry: &SessionEntry, clock: &Clock, naming: Naming) -> Activity {
    let since = clock.since.or(entry.working_since);
    let turn: Vec<&TranscriptItem> = entry
        .view
        .items
        .iter()
        .rev()
        .take_while(|it| {
            !matches!(
                it.kind,
                ItemKind::User { .. } | ItemKind::Exit { .. } | ItemKind::Relaunched { .. }
            )
        })
        .filter(|it| is_top_level(it))
        .collect();
    let open: Vec<(&str, &str, &str)> = turn
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Tool {
                tool_use_id,
                name,
                input,
                result: None,
                ..
            } if !is_hidden(name, false) && !background::is_spawn(name, input) => {
                Some((tool_use_id.as_str(), name.as_str(), input.as_str()))
            }
            _ => None,
        })
        .collect();
    match (open.first(), turn.first().map(|it| &it.kind)) {
        (Some(&tool), _) => Activity {
            more: open.len() - 1,
            ..tool_activity(tool, &entry.view.items, clock, since, naming)
        },
        (None, Some(ItemKind::Thinking { .. })) => work("Thinking…", since),
        (
            None,
            Some(ItemKind::Assistant {
                streaming: true, ..
            }),
        ) => work("Writing…", since),
        _ => work("Working…", since),
    }
}

/// A call's file name, else its summary.
fn target(name: &str, input: &str, naming: Naming) -> String {
    file_path(name, input).map_or_else(
        || summary(name, input, naming),
        |path| base_name(&path).to_string(),
    )
}

/// `toolActivity`.
fn tool_activity(
    (id, name, input): (&str, &str, &str),
    items: &[TranscriptItem],
    clock: &Clock,
    since: Option<f64>,
    naming: Naming,
) -> Activity {
    if matches!(name, "Agent" | "Task") {
        if let Some(sub) = running_subagent(items, &clock.tasks).filter(|s| s.tool_use_id == id) {
            return work(sub.agent, since).detail(sub.last_tool);
        }
        // A later spawn is the latest running subagent; this one still has its own type.
        let kind = subagent_type(name, input);
        if !kind.is_empty() {
            return work(kind, since).detail(Some(summary(name, input, naming)));
        }
    }
    let verb = VERBS.iter().find(|(tool, _)| *tool == name).map_or_else(
        || format!("Running {}", display_name(name, naming)),
        |(_, verb)| verb.to_string(),
    );
    Activity {
        inline: true,
        ..work(verb, since).detail(Some(target(name, input, naming)))
    }
}

struct Subagent {
    tool_use_id: String,
    agent: String,
    last_tool: Option<String>,
}

/// `runningSubagent`, as far as the line reads it. Walks back so the latest spawn wins; nothing
/// before an exit or relaunch still runs.
fn running_subagent(items: &[TranscriptItem], tasks: &[(Task, f64)]) -> Option<Subagent> {
    let mut newest: HashMap<&str, (&str, &str)> = HashMap::new();
    let current = items
        .iter()
        .rev()
        .take_while(|it| !matches!(it.kind, ItemKind::Exit { .. } | ItemKind::Relaunched { .. }));
    for item in current {
        let ItemKind::Tool {
            tool_use_id,
            name,
            input,
            result,
            parent_id,
            ..
        } = &item.kind
        else {
            continue;
        };
        if let Some(parent) = parent_id {
            newest
                .entry(parent.as_str())
                .or_insert((name.as_str(), input.as_str()));
            continue;
        }
        let running = match background::is_spawn(name, input) {
            true => tasks.iter().any(|(t, _)| &t.tool_use_id == tool_use_id),
            false => result.is_none(),
        };
        if !matches!(name.as_str(), "Agent" | "Task") || !running {
            continue;
        }
        let obj = parse_input(input);
        let field = |key: &str| {
            obj.as_ref()
                .and_then(|o| o.get(key))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let agent = field("subagent_type")
            .or(field("description"))
            .unwrap_or(name.as_str());
        // `describeTool`.
        let last_tool = newest.get(tool_use_id.as_str()).map(|&(name, input)| {
            match target(name, input, Naming::default()) {
                detail if detail.is_empty() => name.to_string(),
                detail => format!("{name} {detail}"),
            }
        });
        return Some(Subagent {
            tool_use_id: tool_use_id.clone(),
            agent: agent.to_string(),
            last_tool,
        });
    }
    None
}

/// `ActivityBar`. `now` drives its clock; the mark pulses only while the agent works.
pub fn bar(activity: &Activity, now: f64, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let working = activity.tone == Tone::Work;
    let ink = match activity.tone {
        Tone::Work => Some(t.ink),
        Tone::Wait => Some(t.warn_ink),
        Tone::Quiet => None,
    };
    let detail = activity.detail.as_ref().map(|d| match activity.inline {
        true => d.clone(),
        false => format!("· {d}"),
    });
    tracked(
        "activity",
        div()
            .relative()
            .mb(zpx(6.))
            .px(zpx(4.))
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(zpx(6.))
                    .child(hyprlayer_mark(
                        zpx(14.),
                        if working { t.accent } else { t.ink_dim },
                        working,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .when_some(ink, |el, ink| el.text_color(ink))
                            .child(activity.label.clone()),
                    )
                    .when_some(detail, |el, d| {
                        el.child(div().min_w_0().truncate().child(d))
                    })
                    .when(activity.more > 0, |el| {
                        el.child(div().flex_shrink_0().child(format!("+{}", activity.more)))
                    })
                    .when_some(activity.since, |el, since| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .tabular()
                                .child(format!("· {}", format::running_elapsed(now - since))),
                        )
                    }),
            )
            .when_some(activity.recap.as_ref(), |el, recap| {
                el.child(tracked(
                    "activity:recap",
                    div()
                        .relative()
                        .mt(zpx(4.))
                        .pl(zpx(20.))
                        .child(recap_line(recap, t.ink)),
                ))
            }),
    )
}

/// `recap:` in medium ink, then the recap in italics.
fn recap_line(recap: &str, ink: Hsla) -> StyledText {
    const LEAD: &str = "recap:";
    let text = format!("{LEAD} {recap}");
    let len = text.len();
    StyledText::new(text).with_highlights([
        (
            0..LEAD.len(),
            HighlightStyle {
                color: Some(ink),
                font_weight: Some(FontWeight::MEDIUM),
                ..Default::default()
            },
        ),
        (
            LEAD.len() + 1..len,
            HighlightStyle {
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            },
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::session::store::tests::restored;
    use hyprlayer_models::SessionEvent;

    fn label(harness: Harness) -> Option<String> {
        let events = vec![
            SessionEvent::ToolUse {
                id: "a".into(),
                name: "Task".into(),
                input: "{}".into(),
                parent_id: None,
            },
            SessionEvent::ToolResult {
                tool_use_id: "a".into(),
                content: "Sub-agent started".into(),
                is_error: false,
                parent_id: None,
            },
        ];
        let mut entry = restored(events.clone(), false);
        (entry.live, entry.harness) = (true, Some(harness));
        let waiting = Clock::default().next(&entry, 10_000.);
        let mut done = events;
        done.push(SessionEvent::BackgroundTaskUpdate {
            task_id: "t".into(),
            tool_use_id: Some("a".into()),
            status: "completed".into(),
        });
        entry.view = restored(done, false).view;
        let after = waiting.next(&entry, 20_000.);
        let ctx = Ctx {
            harness: harness.as_str(),
            naming: Naming::default(),
            started: true,
        };
        status(Some(&entry), &after, ctx).map(|a| a.label)
    }

    #[test]
    fn a_codex_subagents_end_clears_the_wait_no_turn_will() {
        let said = label(Harness::Codex).unwrap_or_default();
        assert!(!said.starts_with("Waiting for"), "{said}");
    }

    #[test]
    fn claude_holds_the_wait_for_its_follow_up_turn() {
        assert_eq!(
            label(Harness::Claude).as_deref(),
            Some("Waiting for 1 background agent to finish")
        );
    }
}
