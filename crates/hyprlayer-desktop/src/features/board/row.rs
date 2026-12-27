//! The table's rows, one per live agent or per workstream, and what each reads off its agent.
//! GPUI-free.

use std::collections::HashMap;

use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::terminal::engines::harness_of;
use hyprlayer_core::tool_actions::{Call, Naming, Titles, classify_terminal};
use hyprlayer_models::{ActionCount, ActionKind, PtyAgent, PtyAgentState, TaskProgress};

use super::Live;
use crate::features::agents::model::model_display_name;
use crate::features::dashboard::fleet::{Activity, pty_activity, registry_activity};
use crate::features::session::subagents::{Ask, pty_ask, state_ask};
use crate::features::session::tools::{explore_label, message_to};
use crate::features::terminal::engine_label;
use crate::format::{harness_brand, harness_short_name, title_in};
use crate::status_controls::ContextUse;
use hyprlayer_ui::brand::Brand;

#[derive(Clone, Copy, Debug)]
pub(super) enum Source<'a> {
    Pty(&'a PtyAgent),
    Session(&'a ActiveSession),
}

/// A row's state, most urgent first: a workstream row shows its first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RowState {
    NeedsYou,
    Working,
    Background,
    Failed,
    Finished,
    Idle,
}

impl RowState {
    pub(super) fn of(activity: Option<Activity>) -> Self {
        match activity {
            Some(Activity::NeedsYou) => Self::NeedsYou,
            Some(Activity::Working) => Self::Working,
            Some(Activity::Background) => Self::Background,
            Some(Activity::Error) => Self::Failed,
            Some(Activity::Review) => Self::Finished,
            None => Self::Idle,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Working => "Working",
            Self::Background => "Background",
            Self::Failed => "Failed",
            Self::Finished => "Finished",
            Self::Idle => "Idle",
        }
    }
}

/// A workstream as the table names it.
pub(super) struct Ws<'a> {
    pub(super) id: &'a str,
    pub(super) title: &'a str,
    pub(super) branch: &'a str,
}

/// What the table reads its rows from.
pub(super) struct Inputs<'a> {
    pub(super) workstreams: &'a [Ws<'a>],
    pub(super) live: &'a HashMap<String, Live>,
    pub(super) lead_session: Option<&'a str>,
    pub(super) ptys: &'a [PtyAgent],
    pub(super) sessions: &'a [ActiveSession],
    pub(super) settings: Option<&'a AppSettings>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TableRow {
    /// The agent's session or terminal id; the workstream's id when a row stands for a workstream.
    pub(super) key: String,
    pub(super) workstream_id: String,
    pub(super) workstream: String,
    pub(super) branch: String,
    pub(super) lead: bool,
    pub(super) state: RowState,
    pub(super) agent: Option<RowAgent>,
    /// The session to open, when the agent is one.
    pub(super) session: Option<String>,
    /// The workstream's other agents, when a row stands for a workstream.
    pub(super) others: usize,
    /// What it asks, while it waits on you.
    pub(super) question: Option<String>,
}

impl TableRow {
    pub(super) fn now(&self) -> Option<String> {
        let agent = self.agent.as_ref();
        let summary = || agent.and_then(|a| a.summary.as_deref());
        let ask = || agent.and_then(|a| a.ask.as_deref());
        let now = match self.state {
            RowState::NeedsYou => self.question.as_deref().or_else(ask).or_else(summary),
            _ => summary(),
        };
        now.map(|now| now.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    /// The open question while it waits on you, else the running tool.
    pub(super) fn now_detail(&self) -> Option<&str> {
        let tool = || self.agent.as_ref().and_then(|a| a.activity.as_deref());
        match self.state {
            RowState::NeedsYou => self.question.as_deref().or_else(tool),
            _ => tool(),
        }
    }
}

const LEAD_TITLE: &str = "Lead Engineer";

/// One row per live agent: the Lead's first, then each workstream's sessions, newest first, and
/// its hooked terminals.
pub(super) fn agent_rows(inputs: &Inputs<'_>) -> Vec<TableRow> {
    let mut rows: Vec<TableRow> = inputs
        .workstreams
        .iter()
        .flat_map(|ws| agents_in(inputs, ws))
        .collect();
    rows.sort_by_key(|r| !r.lead);
    rows
}

/// One row per workstream, showing its most urgent agent, the Lead's first.
pub(super) fn workstream_rows(inputs: &Inputs<'_>) -> Vec<TableRow> {
    let mut rows: Vec<TableRow> = inputs
        .workstreams
        .iter()
        .map(|ws| {
            let agents = agents_in(inputs, ws);
            let others = agents.len().saturating_sub(1);
            let lead = agents.iter().any(|a| a.lead);
            agents
                .into_iter()
                .min_by_key(|a| a.state)
                .map(|pick| TableRow {
                    key: ws.id.to_string(),
                    others,
                    lead,
                    workstream: pick_title(lead, ws),
                    ..pick
                })
                .unwrap_or_else(|| TableRow {
                    key: ws.id.to_string(),
                    workstream_id: ws.id.to_string(),
                    workstream: ws.title.to_string(),
                    branch: ws.branch.to_string(),
                    lead: false,
                    state: RowState::Idle,
                    agent: None,
                    session: None,
                    others: 0,
                    question: None,
                })
        })
        .collect();
    rows.sort_by_key(|r| !r.lead);
    rows
}

fn pick_title(lead: bool, ws: &Ws<'_>) -> String {
    match lead {
        true => LEAD_TITLE.to_string(),
        false => ws.title.to_string(),
    }
}

fn agents_in(inputs: &Inputs<'_>, ws: &Ws<'_>) -> Vec<TableRow> {
    let live = inputs.live.get(ws.id);
    let titles = |id: &str| title_in(inputs.sessions, inputs.ptys, id);
    let mut sessions: Vec<&ActiveSession> = (inputs.sessions.iter())
        .filter(|a| a.session.workstream_id == ws.id)
        .collect();
    sessions.sort_by(|a, b| b.session.started_at.total_cmp(&a.session.started_at));
    let sessions = sessions.into_iter().map(|a| {
        let id = a.session.id.as_str();
        let picked = live.filter(|l| l.session.as_deref() == Some(id));
        let activity = picked
            .map(|l| l.activity)
            .or_else(|| registry_activity(&a.session));
        (Source::Session(a), id, picked, activity)
    });
    let ptys = (inputs.ptys.iter())
        .filter(|a| a.hooked && a.workstream_id == ws.id && a.state != PtyAgentState::Exited)
        .map(|a| {
            let id = a.terminal_id.as_str();
            let picked = live.filter(|l| l.terminal.as_deref() == Some(id));
            let activity = picked.map(|l| l.activity).or_else(|| pty_activity(a.state));
            (Source::Pty(a), id, picked, activity)
        });
    sessions
        .chain(ptys)
        .map(|(source, id, picked, activity)| {
            let state = RowState::of(activity);
            let lead = inputs.lead_session == Some(id);
            let session = matches!(source, Source::Session(_)).then(|| id.to_string());
            TableRow {
                key: id.to_string(),
                workstream_id: ws.id.to_string(),
                workstream: pick_title(lead, ws),
                branch: ws.branch.to_string(),
                lead,
                state,
                agent: Some(RowAgent::of(source, inputs.settings, &titles)),
                session,
                others: 0,
                question: picked
                    .filter(|_| state == RowState::NeedsYou)
                    .and_then(|l| l.line.clone()),
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RowAgent {
    /// What the agent named its work: its first prompt's title.
    pub(super) title: Option<String>,
    pub(super) harness: String,
    /// The vendor's mark; `None` for an engine that names no known vendor.
    pub(super) brand: Option<Brand>,
    pub(super) model: Option<String>,
    /// `Tool target` while a turn runs.
    pub(super) activity: Option<String>,
    pub(super) summary: Option<String>,
    pub(super) ask: Option<String>,
    /// Epoch ms; `None` between turns.
    pub(super) turn_started_at: Option<f64>,
    pub(super) tasks: Option<TaskProgress>,
    pub(super) context: Option<ContextUse>,
}

fn action_summary(
    activity: Option<&str>,
    actions: Option<&[ActionCount]>,
    titles: Titles,
) -> Option<String> {
    let naming = Naming {
        titles: Some(titles),
        ..Naming::default()
    };
    // WHY: a server from before the counts sends the `Tool target` string alone.
    let named = || {
        let name = activity?.split_whitespace().next()?;
        match classify_terminal(name, None, Naming::default()) {
            Call::Action(action) => Some(vec![action]),
            Call::Hidden | Call::Ask => None,
        }
    };
    actions
        .map(<[ActionCount]>::to_vec)
        .or_else(named)
        .filter(|actions| !actions.is_empty())
        .map(|actions| explore_label(&actions, true, naming))
}

fn tool_target(
    activity: Option<&str>,
    actions: Option<&[ActionCount]>,
    titles: Titles,
) -> Option<String> {
    let naming = Naming {
        titles: Some(titles),
        ..Naming::default()
    };
    let to = actions
        .into_iter()
        .flatten()
        .find(|action| action.kind == ActionKind::Message)
        .and_then(|action| action.to.as_deref());
    to.map(|to| message_to(to, naming))
        .or_else(|| activity.map(str::to_string))
}

fn engine_brand(engine_id: &str) -> Option<Brand> {
    harness_of(engine_id)
        .map(|h| h.as_str())
        .or_else(|| (engine_id == "antigravity").then_some(engine_id))
        .map(harness_brand)
}

impl RowAgent {
    pub(super) fn of(source: Source<'_>, settings: Option<&AppSettings>, titles: Titles) -> Self {
        match source {
            Source::Pty(agent) => Self {
                summary: (agent.turn_started_at).and_then(|_| {
                    action_summary(agent.activity.as_deref(), agent.actions.as_deref(), titles)
                }),
                ask: pty_ask(agent.state).as_ref().map(Ask::line),
                title: agent.title.clone(),
                harness: engine_label(&agent.engine_id, settings),
                brand: engine_brand(&agent.engine_id),
                model: agent.status.model.clone(),
                activity: agent.turn_started_at.and_then(|_| {
                    tool_target(agent.activity.as_deref(), agent.actions.as_deref(), titles)
                }),
                turn_started_at: agent.turn_started_at,
                tasks: agent.tasks.clone(),
                context: (agent.status.context.as_ref())
                    .and_then(|c| ContextUse::of_terminal(&agent.engine_id, c)),
            },
            Source::Session(active) => {
                let session = &active.session;
                let glance = active.glance.as_ref();
                let model = session.model.as_deref();
                Self {
                    title: session.title.clone().or_else(|| session.preview.clone()),
                    harness: harness_short_name(session.harness).to_string(),
                    brand: Some(harness_brand(session.harness.as_str())),
                    model: model_display_name(model).or_else(|| model.map(str::to_string)),
                    activity: glance.and_then(|g| {
                        tool_target(g.activity.as_deref(), g.actions.as_deref(), titles)
                    }),
                    summary: glance.and_then(|g| {
                        action_summary(g.activity.as_deref(), g.actions.as_deref(), titles)
                    }),
                    ask: state_ask(session.state).as_ref().map(Ask::line),
                    turn_started_at: glance.and_then(|g| g.turn_started_at),
                    tasks: glance.and_then(|g| g.tasks.clone()),
                    context: glance
                        .and_then(|g| g.context)
                        .and_then(|c| ContextUse::of_session(session.harness, c)),
                }
            }
        }
    }
}
