//! Port of `fleet.ts`: each workstream's most urgent agent, from the sessions this client holds
//! open, the server's PTY agents and its session registry. GPUI-free.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use hyprlayer_client::session::transcript::{ItemKind, SessionView, TranscriptItem, is_terminal};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{
    GoalBrief, GoalPauseReason, GoalStatus, GoalStep, PtyAgent, PtyAgentState, Session,
    SessionState,
};
use hyprlayer_server::rpc::WorkstreamView;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::features::dashboard::model::capitalized;
use crate::features::goals::display::{pause_label, step_label};
use crate::features::session::store::{self, SessionEntry};
use crate::features::session::subagents::{Ask, state_ask};
use crate::features::session::tools::{self, Naming, Titles};
use crate::status_controls::ContextUse;

/// `WorkstreamActivity` less idle, which is `None`. The order is `RANK`, so `max` is the most urgent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Activity {
    Review,
    Background,
    Error,
    Working,
    NeedsYou,
}

impl Activity {
    pub fn running(self) -> bool {
        matches!(self, Self::Working | Self::Background)
    }

    pub fn priority(self) -> u8 {
        match self {
            Self::Review => 1,
            Self::Background => 2,
            Self::Working => 3,
            Self::Error => 4,
            Self::NeedsYou => 5,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Background => "background",
            Self::Error => "error",
            Self::Working => "working",
            Self::NeedsYou => "needs-you",
        }
    }
}

/// The open session that speaks for a workstream (`selectFleetKeys`).
#[derive(Clone, Debug, PartialEq)]
pub struct Picked {
    pub activity: Activity,
    pub session_id: String,
    pub line: String,
    pub context: Option<ContextUse>,
    pub since: Option<f64>,
    pub queued: usize,
}

pub struct FleetItem<'a> {
    pub view: &'a WorkstreamView,
    pub activity: Activity,
    pub session_id: Option<String>,
    /// The PTY agent that speaks for it, when one does.
    pub terminal_id: Option<String>,
    pub line: Option<String>,
    pub meter: Option<f32>,
    pub since: Option<f64>,
    pub queued: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counts {
    pub running: usize,
    pub needs_you: usize,
    pub review: usize,
    pub errors: usize,
    pub queued: usize,
}

pub struct Fleet<'a> {
    pub live: Vec<FleetItem<'a>>,
    pub idle: Vec<&'a WorkstreamView>,
    pub counts: Counts,
}

/// `goalActivity`: consulted before a session's own rules; `None` defers to them.
fn goal_activity(brief: Option<&GoalBrief>) -> Option<Activity> {
    let brief = brief?;
    match brief.status {
        GoalStatus::Running if brief.step == Some(GoalStep::Waiting) => Some(Activity::NeedsYou),
        GoalStatus::Running => Some(Activity::Working),
        GoalStatus::Paused => brief
            .pause_reason
            .filter(|r| *r != GoalPauseReason::User)
            .map(|_| Activity::NeedsYou),
        GoalStatus::Met => Some(Activity::Review),
        _ => None,
    }
}

/// `classifyEntry`. The entry keeps no goal brief, so the registry row's is passed in.
pub fn classify(entry: &SessionEntry, goal: Option<&GoalBrief>) -> Option<Activity> {
    let view = &entry.view;
    goal_activity(goal).or_else(|| {
        if store::is_awaiting(view) {
            Some(Activity::NeedsYou)
        } else if store::is_working(view) {
            Some(Activity::Working)
        } else if matches!(
            view.state,
            SessionState::Crashed | SessionState::SpawnFailed
        ) {
            Some(Activity::Error)
        } else if view.state == SessionState::Completed
            || (view.state == SessionState::Running && !view.streaming)
        {
            let background =
                entry.live && !is_terminal(view.state) && background_running(&view.items);
            Some(if background {
                Activity::Background
            } else {
                Activity::Review
            })
        } else {
            None
        }
    })
}

pub use crate::features::session::tools::{naming, working_line};

use crate::format::truthy;

/// `pendingLine`: what the session waits on the user for.
pub fn pending_line(entry: &SessionEntry, naming: Naming) -> String {
    let view = &entry.view;
    if let Some(pending) = &view.pending_question {
        return pending
            .questions
            .iter()
            .map(|q| q.question.split_whitespace().collect::<Vec<_>>().join(" "))
            .find(|q| !q.is_empty())
            .unwrap_or_else(|| "waiting on an answer".into());
    }
    let Some((tool, input)) = pending_tool(view) else {
        return "waiting on a permission".into();
    };
    let summary = tools::summary(tool, input, naming);
    let label = tools::call_label(tool, input, naming);
    if summary.is_empty() && tools::sent_message(tool, input).is_none() {
        tools::asked_line(tool, "", naming)
    } else if summary.is_empty() {
        format!("{label} permission")
    } else {
        format!("{label} · {summary}")
    }
}

pub fn goal_ask(brief: &GoalBrief) -> Option<String> {
    goal_activity(Some(brief)).filter(|a| *a == Activity::NeedsYou)?;
    let words = match brief
        .pause_reason
        .filter(|_| brief.status == GoalStatus::Paused)
    {
        Some(reason) => pause_label(reason),
        None => step_label(GoalStep::Waiting),
    };
    capitalized(words)
}

pub fn entry_ask(entry: &SessionEntry, titles: Titles) -> Option<Ask> {
    let view = Some(&entry.view).filter(|v| store::is_awaiting(v))?;
    if view.pending_question.is_some() {
        return Some(Ask::question());
    }
    pending_tool(view)
        .map(|(tool, input)| Ask::permission(tool, input, naming(entry, titles)))
        .or_else(|| state_ask(view.state))
}

fn pending_tool(view: &SessionView) -> Option<(&str, &str)> {
    view.pending_permission
        .as_ref()
        .map(|p| (p.tool_name.as_str(), p.input.as_str()))
        .or_else(|| {
            view.items.iter().find_map(|it| match &it.kind {
                ItemKind::Permission {
                    tool_name,
                    input,
                    decision: None,
                    ..
                } => Some((tool_name.as_str(), input.as_str())),
                _ => None,
            })
        })
}

/// `selectFleetKeys` over the open entries, each with its registry row's goal brief. The first
/// session seen keeps a tie, as TS's strict `>` does.
pub fn pick<'a>(
    entries: impl IntoIterator<Item = (&'a SessionEntry, Option<&'a GoalBrief>)>,
    titles: Titles,
) -> HashMap<String, Picked> {
    let mut queued: HashMap<&str, usize> = HashMap::new();
    let mut best: HashMap<&str, (Activity, &SessionEntry)> = HashMap::new();
    for (entry, goal) in entries {
        let ws = entry.workstream_id.as_str();
        *queued.entry(ws).or_default() += entry.queued.len();
        let Some(activity) = classify(entry, goal) else {
            continue;
        };
        if best.get(ws).is_none_or(|(cur, _)| activity > *cur) {
            best.insert(ws, (activity, entry));
        }
    }
    best.into_iter()
        .map(|(ws, (activity, entry))| {
            let naming = naming(entry, titles);
            let line = match activity {
                Activity::NeedsYou => pending_line(entry, naming),
                Activity::Working => working_line(&entry.view.items, naming),
                Activity::Background => "background tasks running".into(),
                Activity::Review | Activity::Error => String::new(),
            };
            let live = activity.running();
            let picked = Picked {
                activity,
                session_id: entry.id.clone(),
                line,
                context: entry.context_use().filter(|_| live),
                since: entry
                    .working_since
                    .filter(|_| activity == Activity::Working),
                queued: queued.get(ws).copied().unwrap_or(0),
            };
            (ws.to_string(), picked)
        })
        .collect()
}

/// The goal's brief first, as `classify` reads it for open sessions.
pub fn registry_activity(session: &Session) -> Option<Activity> {
    goal_activity(session.goal.as_ref()).or(match session.state {
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion => {
            Some(Activity::NeedsYou)
        }
        SessionState::Starting => Some(Activity::Working),
        // An unopened session's turn: the registry is all that sees it.
        _ if session.working => Some(Activity::Working),
        _ => None,
    })
}

pub fn stale_lead(sitting: Option<&str>, is_lead: bool, id: &str) -> bool {
    is_lead && sitting.is_some_and(|seat| seat != id)
}

/// `useServerActivity`: the most urgent of the registry's and the hooked PTY agents' activity in `workstream`.
pub fn server_activity(
    rows: &[ActiveSession],
    pty: &[PtyAgent],
    workstream: &str,
    sitting_lead: Option<&str>,
) -> Option<Activity> {
    let registry = (rows.iter())
        .filter(|a| {
            a.session.workstream_id == workstream
                && !stale_lead(sitting_lead, a.session.lead, &a.session.id)
        })
        .filter_map(|a| registry_activity(&a.session))
        .max();
    let pty = (pty.iter())
        .filter(|a| a.hooked && a.workstream_id == workstream)
        .filter_map(|a| pty_activity(a.state))
        .max();
    registry.max(pty)
}

struct Registered<'a> {
    activity: Activity,
    session_id: &'a str,
    since: f64,
}

fn registry_fold(rows: &[ActiveSession]) -> HashMap<&str, Registered<'_>> {
    rows.iter()
        .filter_map(|a| registry_activity(&a.session).map(|activity| (a, activity)))
        .fold(HashMap::new(), |mut out, (a, activity)| {
            let ws = a.session.workstream_id.as_str();
            if out
                .get(ws)
                .is_none_or(|r: &Registered| activity > r.activity)
            {
                let since = a.session.started_at;
                let session_id = a.session.id.as_str();
                out.insert(
                    ws,
                    Registered {
                        activity,
                        session_id,
                        since,
                    },
                );
            }
            out
        })
}

/// `PTY_TO_ACTIVITY[toAgentState(state, false)]`: an unstarted idle agent is idle, never done.
pub fn pty_activity(state: PtyAgentState) -> Option<Activity> {
    match state {
        PtyAgentState::Working => Some(Activity::Working),
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => {
            Some(Activity::NeedsYou)
        }
        PtyAgentState::Idle | PtyAgentState::Starting | PtyAgentState::Exited => None,
    }
}

/// `serverPtyFold`: a background tab never binds, so the server's list is the only source.
fn pty_fold(agents: &[PtyAgent]) -> HashMap<&str, (Activity, &str)> {
    agents
        .iter()
        .filter(|a| a.hooked)
        .filter_map(|a| pty_activity(a.state).map(|act| (a, act)))
        .fold(HashMap::new(), |mut out, (a, act)| {
            let ws = a.workstream_id.as_str();
            if out.get(ws).is_none_or(|(cur, _)| act > *cur) {
                out.insert(ws, (act, a.terminal_id.as_str()));
            }
            out
        })
}

fn meter(picked: &Picked) -> Option<f32> {
    let used = picked.context?.fraction()?;
    Some(used.min(1.0) as f32)
}

/// `foldFleetItem`: the store's pick unless the PTY or the registry is strictly more urgent.
fn fold_item<'a>(
    view: &'a WorkstreamView,
    picked: Option<&Picked>,
    pty: Option<(Activity, &str)>,
    reg: Option<&Registered>,
) -> Option<FleetItem<'a>> {
    enum Source {
        Store,
        Pty,
        Reg,
    }
    let store = picked.map(|p| p.activity);
    let (activity, source) = [
        (pty.map(|(act, _)| act), Source::Pty),
        (reg.map(|r| r.activity), Source::Reg),
    ]
    .into_iter()
    .fold((store, Source::Store), |(cur, src), (next, from)| {
        if next > cur { (next, from) } else { (cur, src) }
    });
    let activity = activity?;
    let base = FleetItem {
        view,
        activity,
        session_id: None,
        terminal_id: None,
        line: None,
        meter: None,
        since: None,
        queued: picked.map_or(0, |p| p.queued),
    };
    Some(match (source, picked, reg) {
        (Source::Reg, _, Some(reg)) => FleetItem {
            session_id: Some(reg.session_id.to_string()),
            since: Some(reg.since),
            ..base
        },
        (Source::Store, Some(p), _) => FleetItem {
            session_id: Some(p.session_id.clone()),
            line: (!p.line.is_empty()).then(|| p.line.clone()),
            meter: meter(p),
            since: p.since,
            ..base
        },
        (Source::Pty, _, _) => FleetItem {
            terminal_id: pty.map(|(_, terminal)| terminal.to_string()),
            ..base
        },
        _ => base,
    })
}

/// `useFleet`'s fold over `views`, in their order; the live ones sort most urgent first.
pub fn fold<'a>(
    views: &'a [WorkstreamView],
    open: &HashMap<String, Picked>,
    pty: &[PtyAgent],
    registry: &[ActiveSession],
) -> Fleet<'a> {
    let reg = registry_fold(registry);
    let ptys = pty_fold(pty);
    let (mut live, idle, queued) = views.iter().fold(
        (Vec::new(), Vec::new(), 0),
        |(mut live, mut idle, queued), view| {
            let id = view.item.id.as_str();
            let picked = open.get(id);
            let item = fold_item(view, picked, ptys.get(id).copied(), reg.get(id));
            let queued = queued + picked.map_or(0, |p| p.queued);
            match item {
                Some(item) => live.push(item),
                None => idle.push(view),
            }
            (live, idle, queued)
        },
    );
    live.sort_by_key(|l| Reverse(l.activity));
    let count = |of: fn(Activity) -> bool| live.iter().filter(|l| of(l.activity)).count();
    let counts = Counts {
        running: count(Activity::running),
        needs_you: count(|a| a == Activity::NeedsYou),
        review: count(|a| a == Activity::Review),
        errors: count(|a| a == Activity::Error),
        queued,
    };
    Fleet { live, idle, counts }
}

static SHELL_TASK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Command running in background with ID:\s*(\S+)\.").unwrap());
static WORKFLOW_TASK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Task ID:\s*(\S+)").unwrap());

/// JS `String(value)` for scalars, else empty.
fn scalar(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// `isBackgroundSpawn`: an Agent backgrounds unless told not to; Bash is the other way round.
fn background_spawn(name: &str, input: &str) -> bool {
    let flag = || tools::parse_input(input).and_then(|o| o.get("run_in_background").cloned());
    match name {
        "Workflow" => true,
        "Agent" | "Task" => flag() != Some(Value::Bool(false)),
        "Bash" => flag() == Some(Value::Bool(true)),
        _ => false,
    }
}

/// `task_id ?? shell_id`.
fn task_id(input: &str) -> String {
    tools::parse_input(input)
        .map(|o| {
            scalar(
                o.get("task_id")
                    .filter(|v| !v.is_null())
                    .or_else(|| o.get("shell_id")),
            )
        })
        .unwrap_or_default()
}

/// Spawns by tool use id, and the task ids their results named.
#[derive(Default)]
struct Tasks {
    open: HashSet<String>,
    ids: HashMap<String, String>,
}

impl Tasks {
    fn end(&mut self, task: &str) {
        if let Some(tool_use) = self.ids.remove(task) {
            self.open.remove(&tool_use);
        }
    }
}

/// `backgroundTasksFromItems(items).length > 0`.
fn background_running(items: &[TranscriptItem]) -> bool {
    let tasks = items.iter().fold(Tasks::default(), |mut t, item| {
        match &item.kind {
            ItemKind::TaskUpdate {
                tool_use_id: Some(tool_use),
                status,
                ..
            } if status == "running" => {
                t.open.insert(tool_use.clone());
            }
            ItemKind::TaskUpdate {
                task_id,
                tool_use_id,
                status,
                ..
            } if status != "running" => {
                let tool_use = tool_use_id.clone().or_else(|| t.ids.get(task_id).cloned());
                if let Some(tool_use) = tool_use {
                    t.open.remove(&tool_use);
                    t.ids.remove(task_id);
                }
            }
            ItemKind::Relaunched { .. } | ItemKind::Exit { .. } => t = Tasks::default(),
            ItemKind::Tool { parent_id, .. } if truthy(parent_id) => {}
            ItemKind::Tool {
                tool_use_id,
                name,
                input,
                result,
                ..
            } if background_spawn(name, input) => {
                if result.as_ref().is_some_and(|r| r.is_error) {
                    return t;
                }
                t.open.insert(tool_use_id.clone());
                let named = result.as_ref().and_then(|r| {
                    [&*SHELL_TASK, &*WORKFLOW_TASK]
                        .iter()
                        .find_map(|re| re.captures(&r.content))
                        .map(|c| c[1].to_string())
                });
                let unnamed = !t.ids.values().any(|v| v == tool_use_id);
                if let Some(id) = named.filter(|_| unnamed) {
                    t.ids.insert(id, tool_use_id.clone());
                }
            }
            ItemKind::Tool {
                name,
                input,
                result,
                ..
            } if name == "TaskStop" || name == "KillBash" => {
                if result.is_some() {
                    t.end(&task_id(input));
                }
            }
            ItemKind::Tool {
                name,
                input,
                result,
                ..
            } if name == "TaskOutput" || name == "BashOutput" => {
                let done = result
                    .as_ref()
                    .is_some_and(|r| r.content.contains("<status>completed</status>"));
                if done {
                    t.end(&task_id(input));
                }
            }
            ItemKind::Tool { input, .. } => {
                let read: Vec<String> = (t.ids.keys())
                    .filter(|id| input.contains(&format!("{id}.output")))
                    .cloned()
                    .collect();
                read.iter().for_each(|id| t.end(id));
            }
            _ => {}
        }
        t
    });
    !tasks.open.is_empty()
}
