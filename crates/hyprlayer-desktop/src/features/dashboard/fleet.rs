//! Port of `fleet.ts`: each workstream's most urgent agent, from the sessions this client holds
//! open, the server's PTY agents and its session registry. GPUI-free.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use hyprlayer_client::session::transcript::{is_terminal, ItemKind, TranscriptItem};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{
    GoalBrief, GoalPauseReason, GoalStatus, GoalStep, PtyAgent, PtyAgentState, Session,
    SessionState,
};
use hyprlayer_server::rpc::WorkstreamView;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::features::session::store::{self, SessionEntry};
use crate::features::session::tools::{self, Naming};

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

    /// `WorkstreamActivityDot`'s `ACTIVITY_PRIORITY` across sources: an error outranks needs-you.
    pub fn priority(self) -> u8 {
        match self {
            Self::Review => 1,
            Self::Background => 2,
            Self::Working => 3,
            Self::NeedsYou => 4,
            Self::Error => 5,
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meter {
    pub tokens: u32,
    pub fraction: f32,
}

/// The open session that speaks for a workstream (`selectFleetKeys`).
#[derive(Clone, Debug, PartialEq)]
pub struct Picked {
    pub activity: Activity,
    pub session_id: String,
    pub line: String,
    pub tokens: Option<u32>,
    pub model: Option<String>,
    pub window: Option<u32>,
    pub since: Option<f64>,
    pub queued: usize,
}

pub struct FleetItem<'a> {
    pub view: &'a WorkstreamView,
    pub activity: Activity,
    pub session_id: Option<String>,
    pub line: Option<String>,
    pub meter: Option<Meter>,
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

fn truthy(id: &Option<String>) -> bool {
    id.as_deref().is_some_and(|s| !s.is_empty())
}

fn file_verb(name: &str) -> Option<&'static str> {
    match name {
        "Read" => Some("reading"),
        "Write" => Some("writing"),
        "Edit" | "MultiEdit" | "NotebookEdit" => Some("editing"),
        _ => None,
    }
}

fn tool_line(name: &str, input: &str, naming: Naming) -> String {
    let summary = tools::summary(name, input, naming);
    if let Some(verb) = file_verb(name) {
        return if summary.is_empty() {
            verb.to_string()
        } else {
            format!("{verb} {}", tools::base_name(&summary))
        };
    }
    match name {
        "Bash" | "BashOutput" if summary.is_empty() => "running a command".into(),
        "Bash" | "BashOutput" => summary,
        "Task" | "Agent" => {
            let kind = tools::subagent_type(name, input);
            match (kind.is_empty(), summary.is_empty()) {
                (false, _) if summary != kind => format!("{kind}: {summary}"),
                (false, _) => format!("running {kind}"),
                (true, false) => format!("subagent: {summary}"),
                (true, true) => "running a subagent".into(),
            }
        }
        _ => {
            let label = tools::display_name(name, naming);
            if summary.is_empty() {
                label
            } else {
                format!("{label} · {summary}")
            }
        }
    }
}

/// `workingLine`: this turn's last top-level tool call, or thinking.
pub fn working_line(items: &[TranscriptItem], naming: Naming) -> String {
    items
        .iter()
        .rev()
        .find_map(|item| match &item.kind {
            ItemKind::Tool {
                name,
                input,
                parent_id,
                result,
                ..
            } if !truthy(parent_id)
                && !tools::is_hidden(name, result.as_ref().is_some_and(|r| r.is_error)) =>
            {
                Some(Some(tool_line(name, input, naming)))
            }
            ItemKind::User { .. } => Some(None),
            _ => None,
        })
        .flatten()
        .unwrap_or_else(|| "thinking…".into())
}

/// How `entry`'s tools are named in its lines.
pub fn naming(entry: &SessionEntry) -> Naming<'_> {
    Naming {
        harness: entry.harness,
        mcp_servers: &entry.view.mcp_servers,
        cwd: None,
    }
}

/// `pendingLine`: what the session waits on the user for.
pub fn pending_line(entry: &SessionEntry, naming: Naming) -> String {
    let view = &entry.view;
    if view.pending_question.is_some() {
        return "waiting on an answer".into();
    }
    let ask = view
        .pending_permission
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
        });
    let Some((tool, input)) = ask else {
        return "waiting on a permission".into();
    };
    let summary = tools::summary(tool, input, naming);
    let label = tools::display_name(tool, naming);
    if summary.is_empty() {
        format!("{label} permission")
    } else {
        format!("{label} · {summary}")
    }
}

/// `selectFleetKeys` over the open entries, each with its registry row's goal brief. The first
/// session seen keeps a tie, as TS's strict `>` does.
pub fn pick<'a>(
    entries: impl IntoIterator<Item = (&'a SessionEntry, Option<&'a GoalBrief>)>,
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
            let naming = naming(entry);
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
                tokens: entry.view.context_tokens.filter(|_| live),
                model: entry.view.model.clone().filter(|_| live),
                window: entry.view.context_window.filter(|_| live),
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
fn registry_activity(session: &Session) -> Option<Activity> {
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

/// `useServerActivity`: the most urgent of the registry's and the hooked PTY agents' activity in `workstream`.
pub fn server_activity(
    rows: &[ActiveSession],
    pty: &[PtyAgent],
    workstream: &str,
) -> Option<Activity> {
    let registry = (rows.iter())
        .filter(|a| a.session.workstream_id == workstream)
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
fn pty_activity(state: PtyAgentState) -> Option<Activity> {
    match state {
        PtyAgentState::Working => Some(Activity::Working),
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => {
            Some(Activity::NeedsYou)
        }
        PtyAgentState::Idle | PtyAgentState::Starting | PtyAgentState::Exited => None,
    }
}

/// `serverPtyFold`: a background tab never binds, so the server's list is the only source.
fn pty_fold(agents: &[PtyAgent]) -> HashMap<&str, Activity> {
    agents
        .iter()
        .filter(|a| a.hooked)
        .filter_map(|a| pty_activity(a.state).map(|act| (a.workstream_id.as_str(), act)))
        .fold(HashMap::new(), |mut out, (ws, act)| {
            if out.get(ws).is_none_or(|cur| act > *cur) {
                out.insert(ws, act);
            }
            out
        })
}

const DEFAULT_WINDOW: u32 = 200_000;
const LONG_WINDOW: u32 = 1_000_000;

fn meter(picked: &Picked) -> Option<Meter> {
    let tokens = picked.tokens?;
    let window = picked.window.unwrap_or(
        if picked.model.as_deref().is_some_and(|m| m.contains("[1m]")) {
            LONG_WINDOW
        } else {
            DEFAULT_WINDOW
        },
    );
    Some(Meter {
        tokens,
        fraction: (tokens as f32 / window as f32).min(1.0),
    })
}

/// `foldFleetItem`: the store's pick unless the PTY or the registry is strictly more urgent.
fn fold_item<'a>(
    view: &'a WorkstreamView,
    picked: Option<&Picked>,
    pty: Option<Activity>,
    reg: Option<&Registered>,
) -> Option<FleetItem<'a>> {
    enum Source {
        Store,
        Pty,
        Reg,
    }
    let store = picked.map(|p| p.activity);
    let (activity, source) = [(pty, Source::Pty), (reg.map(|r| r.activity), Source::Reg)]
        .into_iter()
        .fold((store, Source::Store), |(cur, src), (next, from)| {
            if next > cur {
                (next, from)
            } else {
                (cur, src)
            }
        });
    let activity = activity?;
    let base = FleetItem {
        view,
        activity,
        session_id: None,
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
                task_id,
                tool_use_id,
                status,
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
