//! `ActivityBar.tsx` over `activityStatus.ts`: what the agent is doing, its clock, and the recap
//! of a turn that ended out of view. `SessionEntry` keeps no turn clock, so each open session's
//! bar folds `nextTurn` over its model's changes.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::BorrowAppContext as _;
use gpui::{
    div, svg, AnyElement, App, AppContext as _, Context, Easing, Entity, FontStyle, FontWeight,
    HighlightStyle, Hsla, IntoElement, ParentElement as _, Render, Styled as _, StyledText,
    Subscription, TimedTransformation, Transformation, WeakEntity, Window,
};
use hyprlayer_client::session::transcript::{
    has_pending_permission, is_terminal, ItemKind, TranscriptItem,
};
use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_core::SessionState;
use hyprlayer_models::GoalStatus;
use hyprlayer_ui::brand::hyprlayer_mark;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::background::{self, Task};
use super::{extras, now_ms, prompts, Extras};
use crate::features::session::composer::Composer;
use crate::features::session::model::SessionModel;
use crate::features::session::store::{self, SessionEntry};
use crate::features::session::sync::TurnAuthor;
use crate::features::session::tools::{self, Naming};
use crate::features::session::transcript::harness_label;
use crate::io::Io;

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

/// The mark's three layers, each its own SVG so each pulses alone, at Tauri's opacities.
const LAYERS: [(&[u8], f32); 3] = [
    (br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" fill="none"><path d="M16 26 4 20l12-6 12 6-12 6Z" fill="currentColor"/></svg>"#, 0.35),
    (br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" fill="none"><path d="M16 22 4 16l12-6 12 6-12 6Z" fill="currentColor"/></svg>"#, 0.6),
    (br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" fill="none"><path d="M16 18 4 12l12-6 12 6-12 6Z" fill="currentColor"/></svg>"#, 1.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Work,
    Wait,
    Quiet,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub label: String,
    pub detail: Option<String>,
    pub tone: Tone,
    pub since: Option<f64>,
    /// Other foreground calls still open beside the one named.
    pub more: usize,
    /// The label is a verb and the detail its object, so no separator between them.
    pub inline: bool,
    pub recap: Option<String>,
}

fn work(label: impl Into<String>, since: Option<f64>) -> Activity {
    Activity {
        label: label.into(),
        detail: None,
        tone: Tone::Work,
        since,
        more: 0,
        inline: false,
        recap: None,
    }
}

fn quiet(label: impl Into<String>, since: Option<f64>) -> Activity {
    Activity {
        tone: Tone::Quiet,
        ..work(label, since)
    }
}

/// Background agents and workflows still running when a turn ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pending {
    agents: usize,
    workflows: usize,
    shells: usize,
}

impl Pending {
    fn of(tasks: &[Task]) -> Self {
        tasks.iter().fold(Self::default(), |p, t| match t.kind {
            background::Kind::Agent => Self {
                agents: p.agents + 1,
                ..p
            },
            background::Kind::Workflow => Self {
                workflows: p.workflows + 1,
                ..p
            },
            background::Kind::Shell => Self {
                shells: p.shells + 1,
                ..p
            },
        })
    }

    fn holds(self) -> bool {
        self.agents > 0 || self.workflows > 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LastTurn {
    ms: f64,
    ended_at: f64,
    waiting: Option<Pending>,
}

/// `nextTurn`'s fields of a store entry.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Turn {
    since: Option<f64>,
    last: Option<LastTurn>,
    wait_since: Option<f64>,
}

struct Recap {
    text: String,
    ended_at: f64,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `formatElapsed`.
pub(super) fn format_elapsed(ms: f64) -> String {
    let secs = ms.max(0.0) / 1000.0;
    let mins = (secs / 60.0).floor() as u64;
    match () {
        _ if secs < 60.0 => format!("{secs:.1}s"),
        _ if mins < 60 => format!("{mins}m {:02}s", (secs % 60.0).floor() as u64),
        _ => format!("{}h {:02}m", mins / 60, mins % 60),
    }
}

/// `formatRunningElapsed`: whole seconds under a minute.
fn running_elapsed(ms: f64) -> String {
    let secs = ms.max(0.0) / 1000.0;
    if secs < 60.0 {
        format!("{}s", secs.floor() as u64)
    } else {
        format_elapsed(ms)
    }
}

fn waiting_label(p: Pending) -> String {
    let parts: Vec<String> = [
        (p.agents > 0).then(|| plural(p.agents, "background agent", "background agents")),
        (p.workflows > 0).then(|| plural(p.workflows, "dynamic workflow", "dynamic workflows")),
    ]
    .into_iter()
    .flatten()
    .collect();
    format!("Waiting for {} to finish", parts.join(" and "))
}

/// Harness spawn isn't part of a turn; approval waits are, and so is a reload mid-turn.
fn in_turn(entry: &SessionEntry) -> bool {
    store::is_busy(&entry.view) && entry.view.state != SessionState::Starting
}

/// `nextTurn`, minus `closed`: a turn that opens and ends inside one catch-up read never shows busy here.
fn next_turn(prev: Option<(bool, &Turn)>, next: &SessionEntry, tasks: &[Task], now: f64) -> Turn {
    let prev_since = prev.filter(|(busy, _)| *busy).and_then(|(_, t)| t.since);
    let prev_wait = prev.and_then(|(_, t)| t.wait_since);
    let state = next.view.state;
    if in_turn(next) || (prev_since.is_some() && state == SessionState::Starting) {
        return Turn {
            since: Some(prev_since.unwrap_or(now)),
            last: None,
            wait_since: prev_wait,
        };
    }
    // A respawn or exit drops its background tasks.
    let wait_since = prev_wait.filter(|_| !is_terminal(state) && state != SessionState::Starting);
    let pending = Pending::of(tasks);
    let Some(prev_since) = prev_since else {
        // A reload loses the wait's start; the follow-up is timed from here.
        let reloaded = wait_since.is_none()
            && next.live
            && !is_terminal(state)
            && !store::is_busy(&next.view)
            && pending.holds();
        return match reloaded {
            true => Turn {
                since: None,
                last: Some(LastTurn {
                    ms: 0.0,
                    ended_at: now,
                    waiting: Some(pending),
                }),
                wait_since: Some(now),
            },
            false => Turn {
                since: None,
                last: prev.and_then(|(_, t)| t.last),
                wait_since,
            },
        };
    };
    match pending.holds() {
        true => Turn {
            since: None,
            last: Some(LastTurn {
                ms: now - prev_since,
                ended_at: now,
                waiting: Some(pending),
            }),
            wait_since: Some(wait_since.unwrap_or(prev_since)),
        },
        false => Turn {
            since: None,
            last: Some(LastTurn {
                ms: now - wait_since.unwrap_or(prev_since),
                ended_at: now,
                waiting: None,
            }),
            wait_since: None,
        },
    }
}

/// `recapWanted`; a running goal's turns get none, so a goal never pays for a recap per iteration.
fn recap_wanted(
    prev: Option<&LastTurn>,
    last: Option<&LastTurn>,
    entry: &SessionEntry,
    goal_running: bool,
) -> bool {
    last.is_some_and(|l| {
        Some(l) != prev
            && l.waiting.is_none()
            && entry.turn_author != TurnAuthor::Other
            && !is_terminal(entry.view.state)
            && !goal_running
    })
}

/// `goal?.status === "running"`, from the live sessions list, which `GoalChanged` re-reads.
fn goal_running(session: &str, cx: &App) -> bool {
    extras(cx).and_then(|e| e.nav.upgrade()).is_some_and(|nav| {
        nav.read(cx).sessions.read(cx).last().is_some_and(|rows| {
            rows.iter().any(|a| {
                a.session.id == session
                    && a.session
                        .goal
                        .as_ref()
                        .is_some_and(|g| g.status == GoalStatus::Running)
            })
        })
    })
}

fn naming(entry: &SessionEntry) -> Naming<'_> {
    Naming {
        harness: entry.harness,
        mcp_servers: &entry.view.mcp_servers,
        cwd: None,
    }
}

fn top_level(item: &TranscriptItem) -> bool {
    !matches!(
        &item.kind,
        ItemKind::Assistant {
            parent_id: Some(_),
            ..
        } | ItemKind::Thinking {
            parent_id: Some(_),
            ..
        } | ItemKind::Skill {
            parent_id: Some(_),
            ..
        } | ItemKind::Tool {
            parent_id: Some(_),
            ..
        }
    )
}

fn tool_activity(
    name: &str,
    input: &str,
    since: Option<f64>,
    more: usize,
    naming: Naming,
) -> Activity {
    let kind = tools::subagent_type(name, input);
    if !kind.is_empty() {
        let summary = tools::summary(name, input, naming);
        return Activity {
            detail: (!summary.is_empty()).then_some(summary),
            more,
            ..work(kind, since)
        };
    }
    let detail = tools::file_path(name, input)
        .map(|f| tools::base_name(&f).to_string())
        .unwrap_or_else(|| tools::summary(name, input, naming));
    let verb = VERBS.iter().find(|(n, _)| *n == name).map_or_else(
        || format!("Running {}", tools::display_name(name, naming)),
        |(_, v)| v.to_string(),
    );
    Activity {
        detail: (!detail.is_empty()).then_some(detail),
        more,
        inline: true,
        ..work(verb, since)
    }
}

/// Reads only the current turn: everything after the last user message, exit or relaunch.
fn stream_activity(entry: &SessionEntry, turn: &Turn) -> Activity {
    let since = turn.since.or(entry.working_since);
    let current: Vec<&TranscriptItem> = entry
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
        .filter(|it| top_level(it))
        .collect();
    let open: Vec<(&str, &str)> = current
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Tool {
                name,
                input,
                result: None,
                ..
            } if !tools::is_hidden(name, false) && !background::is_spawn(name, input) => {
                Some((name.as_str(), input.as_str()))
            }
            _ => None,
        })
        .collect();
    match (open.first(), current.first().map(|it| &it.kind)) {
        (Some((name, input)), _) => {
            tool_activity(name, input, since, open.len() - 1, naming(entry))
        }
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

/// `activityStatus`: one line on what the agent is doing right now; `None` when idle or ended.
fn status(
    entry: Option<&SessionEntry>,
    turn: &Turn,
    recap: Option<&Recap>,
    tasks: &[Task],
    starting: bool,
) -> Option<Activity> {
    let harness = harness_label(entry.and_then(|e| e.harness));
    let Some(entry) = entry else {
        return starting.then(|| work(format!("Connecting to {harness}…"), None));
    };
    let view = &entry.view;
    if is_terminal(view.state) {
        return None;
    }
    if view.state == SessionState::Starting {
        return Some(work(format!("Connecting to {harness}…"), None));
    }
    let busy = store::is_busy(view);
    let other = entry
        .sync
        .as_ref()
        .filter(|s| s.working_device.is_some() || (entry.turn_author == TurnAuthor::Other && busy))
        .map(|s| match s.device_label() {
            "another device" => "Another device".to_string(),
            device => device.to_string(),
        });
    let waited = entry.awaiting_since;
    if view.pending_question.is_some() {
        return Some(match &other {
            Some(d) => quiet(format!("{d} is waiting for an answer"), waited),
            None => Activity {
                tone: Tone::Wait,
                ..work("Waiting for your answer", waited)
            },
        });
    }
    if view.state == SessionState::AwaitingPermission || has_pending_permission(view) {
        if let Some(d) = &other {
            return Some(quiet(format!("{d} is waiting for approval"), waited));
        }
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
        return Some(Activity {
            detail: tool.map(|t| tools::display_name(t, naming(entry))),
            tone: Tone::Wait,
            ..work("Waiting for approval", waited)
        });
    }
    if view.items.last().is_some_and(|it| {
        matches!(
            it.kind,
            ItemKind::Relaunched {
                reason: Some(_),
                ..
            }
        )
    }) {
        return Some(work(
            format!("Reloading {harness} for the new provider settings…"),
            None,
        ));
    }
    if let Some(d) = other {
        return Some(work(format!("{d} is working…"), None));
    }
    if view.streaming {
        return Some(stream_activity(entry, turn));
    }
    let last = turn.last?;
    // Held until the follow-up turn ends, not until the task does, so it never flashes "done".
    if let (Some(waiting), Some(_)) = (last.waiting, turn.wait_since) {
        return Some(quiet(waiting_label(waiting), None));
    }
    let at = chrono::DateTime::from_timestamp_millis(last.ended_at as i64)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%-I:%M %p")
                .to_string()
        })
        .unwrap_or_default();
    let shells = Pending::of(tasks).shells;
    let running = match shells {
        0 => String::new(),
        n => format!(" · {} still running", plural(n, "shell", "shells")),
    };
    let verb = DONE_VERBS[(last.ended_at as u64 % DONE_VERBS.len() as u64) as usize];
    Some(Activity {
        detail: Some(format!("done {at}{running}")),
        recap: recap
            .filter(|r| r.ended_at == last.ended_at)
            .map(|r| r.text.clone()),
        ..quiet(format!("{verb} for {}", format_elapsed(last.ms)), None)
    })
}

/// `Elapsed`: its own view, so its 1 Hz tick notifies nothing else; the tick stops with the clock.
pub struct Elapsed {
    since: Option<f64>,
    now: f64,
    generation: u64,
    renders: u64,
}

impl Elapsed {
    fn set(&mut self, since: Option<f64>, io: &Io, cx: &mut Context<Self>) {
        if self.since == since {
            return;
        }
        self.since = since;
        self.now = now_ms();
        self.generation += 1;
        if since.is_some() {
            self.tick(self.generation, io.clone(), cx);
        }
        cx.notify();
    }

    /// On the io thread's clock, so it runs in a test as in the app.
    fn tick(&self, generation: u64, io: Io, cx: &mut Context<Self>) {
        let sleep = io.spawn(async { tokio::time::sleep(Duration::from_secs(1)).await });
        cx.spawn(async move |this, cx| {
            let _ = sleep.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation && this.since.is_some() {
                    this.now = now_ms();
                    this.tick(generation, io, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn text(&self) -> Option<String> {
        self.since.map(|s| running_elapsed(self.now - s))
    }
}

impl Render for Elapsed {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        div()
            .flex_shrink_0()
            .tabular()
            .children(self.text().map(|t| format!("· {t}")))
    }
}

/// One open session's bar: its turn clock, the recap and the background tasks' start times.
pub struct ActivityBar {
    model: WeakEntity<SessionModel>,
    turn: Turn,
    busy: bool,
    seen: bool,
    recap: Option<Recap>,
    asked: HashSet<u64>,
    started: HashMap<String, f64>,
    /// The background tasks of the last change, read once per change.
    tasks: Vec<Task>,
    tasks_open: bool,
    elapsed: Entity<Elapsed>,
    io: Io,
    _subscriptions: Vec<Subscription>,
}

impl ActivityBar {
    fn new(model: &Entity<SessionModel>, io: Io, cx: &mut Context<Self>) -> Self {
        let elapsed = cx.new(|_| Elapsed {
            since: None,
            now: now_ms(),
            generation: 0,
            renders: 0,
        });
        let id = model.entity_id();
        let subscriptions = vec![
            cx.observe(model, |this, model, cx| this.step(&model, cx)),
            cx.observe_release(model, move |_, _, cx| {
                cx.update_global::<Extras, _>(|e, _| e.bars.remove(&id));
            }),
        ];
        let mut this = Self {
            model: model.downgrade(),
            turn: Turn::default(),
            busy: false,
            seen: false,
            recap: None,
            asked: HashSet::new(),
            started: HashMap::new(),
            tasks: Vec::new(),
            tasks_open: false,
            elapsed,
            io,
            _subscriptions: subscriptions,
        };
        this.step(model, cx);
        this
    }

    fn step(&mut self, model: &Entity<SessionModel>, cx: &mut Context<Self>) {
        let now = now_ms();
        let m = model.read(cx);
        let Some(entry) = m.entry() else {
            return;
        };
        let tasks = background::tasks(&entry.view.items);
        let prev = self.seen.then_some((self.busy, &self.turn));
        let turn = next_turn(prev, entry, &tasks, now);
        let goal = goal_running(m.id(), cx);
        let wanted = recap_wanted(self.turn.last.as_ref(), turn.last.as_ref(), entry, goal)
            .then(|| (m.id().to_string(), entry.workstream_id.clone()));
        self.started = tasks
            .iter()
            .map(|t| {
                let at = self.started.get(&t.tool_use_id).copied().unwrap_or(now);
                (t.tool_use_id.clone(), at)
            })
            .collect();
        self.tasks_open &= !tasks.is_empty();
        self.busy = store::is_busy(&entry.view);
        self.seen = true;
        if turn.since.is_some() {
            self.recap = None;
        }
        let since = status(Some(entry), &turn, None, &tasks, false).and_then(|a| a.since);
        self.turn = turn;
        self.tasks = tasks;
        let io = self.io.clone();
        self.elapsed.update(cx, |e, cx| e.set(since, &io, cx));
        if let (Some((session, workstream)), Some(last)) = (wanted, turn.last) {
            self.recap_if_away(session, workstream, last.ended_at, cx);
        }
        cx.notify();
    }

    /// `recapIfAway`: only for a turn that ended out of view; a failure (recaps off) leaves none.
    fn recap_if_away(
        &mut self,
        session: String,
        workstream: String,
        ended_at: f64,
        cx: &mut Context<Self>,
    ) {
        if !self.asked.insert(ended_at as u64) || visible(&session, &workstream, cx) {
            return;
        }
        let Some(client) = extras(cx).and_then(|e| e.connection.read(cx).client()) else {
            return;
        };
        let asked = self
            .io
            .spawn(async move { client.recap_session(session).await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(text))) = asked.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.turn.last.is_some_and(|l| l.ended_at == ended_at) && !text.is_empty() {
                    this.recap = Some(Recap { text, ended_at });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn activity(&self, starting: bool, cx: &App) -> Option<Activity> {
        let model = self.model.upgrade()?;
        status(
            model.read(cx).entry(),
            &self.turn,
            self.recap.as_ref(),
            &self.tasks,
            starting,
        )
    }

    pub(super) fn tasks_open(&self) -> bool {
        self.tasks_open
    }

    /// The open list's elapsed times tick each second until it closes.
    pub(super) fn set_tasks_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let opened = open && !self.tasks_open;
        self.tasks_open = open;
        if opened {
            self.tick_tasks(cx);
        }
        cx.notify();
    }

    fn tick_tasks(&self, cx: &mut Context<Self>) {
        let sleep = self
            .io
            .spawn(async { tokio::time::sleep(Duration::from_secs(1)).await });
        cx.spawn(async move |this, cx| {
            let _ = sleep.await;
            let _ = this.update(cx, |this, cx| {
                if this.tasks_open {
                    this.tick_tasks(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn tasks(&self) -> Vec<(Task, Option<f64>)> {
        self.tasks
            .iter()
            .map(|t| (t.clone(), self.started.get(&t.tool_use_id).copied()))
            .collect()
    }
}

/// `isSessionVisible`: the window is focused, its workstream shown and its tab a pane's active one.
fn visible(session: &str, workstream: &str, cx: &App) -> bool {
    let Some(nav) = extras(cx).and_then(|e| e.nav.upgrade()) else {
        return false;
    };
    let nav = nav.read(cx);
    cx.active_window().is_some()
        && nav.route.item() == Some(workstream)
        && nav.state.tabs.get(workstream).is_some_and(|tabs| {
            tabs.tabs
                .iter()
                .any(|t| t.spec.key.as_deref() == Some(session) && nav.shows(workstream, t.id))
        })
}

/// The open session's bar, made on first sight and dropped with its model.
pub(super) fn bar(model: &Entity<SessionModel>, cx: &mut App) -> Option<Entity<ActivityBar>> {
    let id = model.entity_id();
    let found = extras(cx)?.bars.get(&id).cloned();
    if found.is_some() {
        return found;
    }
    let io = extras(cx)?.io.clone();
    let bar = cx.new(|cx| ActivityBar::new(model, io, cx));
    cx.update_global::<Extras, _>(|e, _| e.bars.insert(id, bar.clone()));
    Some(bar)
}

impl Render for ActivityBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.activity(false, cx);
        render_bar(shown, Some(self.elapsed.clone()), cx)
    }
}

fn label_color(tone: Tone, t: Tokens) -> Option<Hsla> {
    match tone {
        Tone::Wait => Some(t.warn_ink),
        Tone::Quiet => None,
        Tone::Work => Some(t.ink),
    }
}

/// `HyprlayerMark`: the renderer pulses each layer, so a working bar draws no frames itself.
fn mark(working: bool, color: Hsla) -> AnyElement {
    if !working {
        return hyprlayer_mark(zpx(14.))
            .text_color(color)
            .into_any_element();
    }
    div()
        .relative()
        .flex_none()
        .size(zpx(14.))
        .children(LAYERS.iter().map(|(data, base)| {
            svg()
                .absolute()
                .top_0()
                .left_0()
                .size(zpx(14.))
                .data(data)
                .text_color(color)
                .with_timed_transformation(
                    TimedTransformation::new(Duration::from_millis(1500))
                        .from(Transformation::alpha(base * 0.5))
                        .to(Transformation::alpha(*base))
                        .alternate()
                        .with_easing(Easing::EaseInOut)
                        .with_max_fps(20.),
                )
        }))
        .into_any_element()
}

fn render_bar(
    activity: Option<Activity>,
    elapsed: Option<Entity<Elapsed>>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let Some(a) = activity else {
        return div().into_any_element();
    };
    let working = a.tone == Tone::Work;
    let recap = a.recap.map(|r| {
        let lead = "recap: ";
        let text = format!("{lead}{r}");
        let marks = vec![
            (
                0..lead.len() - 1,
                HighlightStyle {
                    color: Some(t.ink),
                    font_weight: Some(FontWeight::MEDIUM),
                    ..Default::default()
                },
            ),
            (
                lead.len()..text.len(),
                HighlightStyle {
                    font_style: Some(FontStyle::Italic),
                    ..Default::default()
                },
            ),
        ];
        tracked(
            "activity-recap",
            div()
                .relative()
                .mt(zpx(4.))
                .pl(zpx(20.))
                .child(StyledText::new(text).with_highlights(marks)),
        )
    });
    div()
        .mb(zpx(6.))
        .px(zpx(4.))
        .typed(Type::Meta)
        .text_color(t.ink_dim)
        .child(tracked(
            "activity-bar",
            div()
                .relative()
                .min_w_0()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .child(mark(working, if working { t.accent } else { t.ink_dim }))
                .child(
                    div()
                        .flex_shrink_0()
                        .when_some(label_color(a.tone, t), |el, c| el.text_color(c))
                        .child(a.label),
                )
                .when_some(a.detail, |el, d| {
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(format!("{}{d}", if a.inline { "" } else { "· " })),
                    )
                })
                .when(a.more > 0, |el| {
                    el.child(div().flex_shrink_0().child(format!("+{}", a.more)))
                })
                .when_some(elapsed.filter(|_| a.since.is_some()), |el, e| {
                    el.child(tracked("activity-elapsed", div().relative().child(e)))
                }),
        ))
        .children(recap)
        .into_any_element()
}

/// `PromptChips` and `ActivityBar`, in Tauri's order above the composer box.
#[allow(clippy::too_many_arguments)]
pub fn above_composer(
    session: Option<&Entity<SessionModel>>,
    prompts: &[CustomPrompt],
    project: &str,
    draft: &str,
    starting: bool,
    fill: prompts::Fill,
    cx: &mut Context<Composer>,
) -> impl IntoElement {
    let chips = prompts::chips(prompts, project, draft, fill, cx);
    let bar = session.and_then(|m| bar(m, cx));
    div().flex().flex_col().children(chips).map(|el| match bar {
        Some(bar) => el.child(bar),
        // Before the session exists, only a start in flight has a line.
        None => el.child(render_bar(
            status(None, &Turn::default(), None, &[], starting),
            None,
            cx,
        )),
    })
}

pub fn dump(model: &Entity<SessionModel>, cx: &App) -> Option<Value> {
    let bar = extras(cx)?.bars.get(&model.entity_id())?.read(cx);
    let a = bar.activity(false, cx)?;
    let elapsed = bar.elapsed.read(cx);
    Some(json!({
        "label": a.label,
        "detail": a.detail,
        "tone": format!("{:?}", a.tone).to_lowercase(),
        "more": a.more,
        "elapsed": a.since.and(elapsed.text()),
        "recap": a.recap,
        "renders": elapsed.renders,
    }))
}
