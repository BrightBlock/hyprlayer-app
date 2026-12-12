//! The table's rows, one per live agent or per workstream, and what each reads off its agent.
//! GPUI-free.

use std::collections::HashMap;

use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::terminal::engines::harness_of;
use hyprlayer_models::{PtyAgent, PtyAgentState, TaskProgress};

use super::Live;
use crate::features::agents::model::model_display_name;
use crate::features::dashboard::fleet::{pty_activity, registry_activity, Activity};
use crate::features::terminal::engine_label;
use crate::format::{harness_brand, harness_short_name};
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
    Failed,
    Finished,
    Idle,
}

impl RowState {
    pub(super) fn of(activity: Option<Activity>) -> Self {
        match activity {
            Some(Activity::NeedsYou) => Self::NeedsYou,
            Some(Activity::Working | Activity::Background) => Self::Working,
            Some(Activity::Error) => Self::Failed,
            Some(Activity::Review) => Self::Finished,
            None => Self::Idle,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Working => "Working",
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
    /// The open question while it waits on you, else the running tool.
    pub(super) fn now(&self) -> Option<&str> {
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
                agent: Some(RowAgent::of(source, inputs.settings)),
                session,
                others: 0,
                question: picked
                    .filter(|_| state == RowState::NeedsYou)
                    .and_then(|l| l.line.clone()),
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ContextUse {
    pub(super) tokens: u32,
    pub(super) window: u32,
    pub(super) percent: u32,
}

impl ContextUse {
    /// The CLI's own percent when it gave one, else the share of the window, rounded.
    fn new(tokens: u32, window: u32, reported: Option<u32>) -> Self {
        let share = || {
            let (tokens, window) = (u64::from(tokens), u64::from(window.max(1)));
            ((tokens * 100 + window / 2) / window) as u32
        };
        Self {
            tokens,
            window,
            percent: reported.unwrap_or_else(share),
        }
    }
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
    /// Epoch ms; `None` between turns.
    pub(super) turn_started_at: Option<f64>,
    pub(super) tasks: Option<TaskProgress>,
    pub(super) context: Option<ContextUse>,
}

impl RowAgent {
    pub(super) fn of(source: Source<'_>, settings: Option<&AppSettings>) -> Self {
        match source {
            Source::Pty(agent) => Self {
                title: agent.title.clone(),
                harness: engine_label(&agent.engine_id, settings),
                brand: harness_of(&agent.engine_id).map(|h| harness_brand(h.as_str())),
                model: agent.status.model.clone(),
                activity: (agent.activity.clone()).filter(|_| agent.turn_started_at.is_some()),
                turn_started_at: agent.turn_started_at,
                tasks: agent.tasks.clone(),
                context: agent
                    .status
                    .context
                    .as_ref()
                    .map(|c| ContextUse::new(c.tokens, c.window, c.percent)),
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
                    activity: glance.and_then(|g| g.activity.clone()),
                    turn_started_at: glance.and_then(|g| g.turn_started_at),
                    tasks: glance.and_then(|g| g.tasks.clone()),
                    context: glance.and_then(|g| g.context).and_then(|c| {
                        let window = c.window.filter(|w| *w > 0)?;
                        Some(ContextUse::new(c.tokens, window, None))
                    }),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use hyprlayer_models::{
        PtyAgentContext, PtyAgentStatus, RuntimeEvent, SessionContext, SessionGlance,
    };
    use serde_json::json;

    use super::*;
    use crate::services::patch_glance;

    fn pty(terminal: &str, workstream: &str, state: PtyAgentState) -> PtyAgent {
        PtyAgent {
            terminal_id: terminal.into(),
            workstream_id: workstream.into(),
            engine_id: "claude-code".into(),
            state,
            provider_session_id: None,
            activity: None,
            last_reply: None,
            last_reply_stale: false,
            spawned_by: None,
            hooked: true,
            title: None,
            status: PtyAgentStatus::default(),
            turn_started_at: None,
            tasks: None,
        }
    }

    #[test]
    fn a_terminal_agent_shows_its_harness_mark_when_its_engine_has_one() {
        let brand = |engine: &str| {
            let agent = PtyAgent {
                engine_id: engine.into(),
                ..pty("t1", "w1", PtyAgentState::Idle)
            };
            RowAgent::of(Source::Pty(&agent), None).brand
        };
        assert_eq!(brand("claude-code"), Some(Brand::Claude));
        assert_eq!(brand("codex"), Some(Brand::OpenAi));
        assert_eq!(brand("aider"), None, "not shown as Claude");
    }

    fn session(id: &str, started_at: f64, model: Option<&str>) -> ActiveSession {
        serde_json::from_value(json!({
            "session": {
                "id": id,
                "workstreamId": "w1",
                "stage": "general",
                "harness": "claude",
                "claudeSessionId": null,
                "cwd": "/wt",
                "state": "running",
                "model": model,
                "costUsd": null,
                "startedAt": started_at,
                "endedAt": null,
                "exitSummary": null,
            },
            "workstream": {
                "id": "w1",
                "projectPath": "/p",
                "title": "t",
                "slug": "t",
                "branch": "b",
                "worktreePath": "/wt",
                "baseBranch": "main",
                "worktreeMode": "isolated",
                "stage": "general",
                "status": "active",
                "createdAt": 0.0,
                "updatedAt": 0.0,
            },
        }))
        .expect("an active session")
    }

    fn live(session: Option<&str>, terminal: Option<&str>) -> Live {
        Live {
            activity: Activity::Working,
            session: session.map(str::to_string),
            terminal: terminal.map(str::to_string),
            line: None,
        }
    }

    fn keys(rows: &[TableRow]) -> Vec<(&str, RowState, usize)> {
        rows.iter()
            .map(|r| (r.key.as_str(), r.state, r.others))
            .collect()
    }

    fn in_ws(mut a: ActiveSession, ws: &str) -> ActiveSession {
        a.session.workstream_id = ws.into();
        a
    }

    #[test]
    fn agents_list_the_lead_first_then_each_workstreams_agents() {
        let workstreams = [
            Ws {
                id: "w1",
                title: "Table",
                branch: "b1",
            },
            Ws {
                id: "w2",
                title: "Flood",
                branch: "b2",
            },
            Ws {
                id: "lead",
                title: "main",
                branch: "main",
            },
        ];
        let ptys = [
            pty("t1", "w2", PtyAgentState::AwaitingQuestion),
            pty("gone", "w2", PtyAgentState::Exited),
        ];
        let sessions = [
            session("old", 1.0, None),
            session("new", 2.0, None),
            in_ws(session("lead-s", 0.5, None), "lead"),
        ];
        let live = HashMap::from([(
            "w2".to_string(),
            Live {
                activity: Activity::NeedsYou,
                line: Some("Push the branch now?".into()),
                ..live(None, Some("t1"))
            },
        )]);
        let inputs = Inputs {
            workstreams: &workstreams,
            live: &live,
            lead_session: Some("lead-s"),
            ptys: &ptys,
            sessions: &sessions,
            settings: None,
        };
        let rows = agent_rows(&inputs);
        assert_eq!(
            keys(&rows),
            [
                ("lead-s", RowState::Idle, 0),
                ("new", RowState::Idle, 0),
                ("old", RowState::Idle, 0),
                ("t1", RowState::NeedsYou, 0),
            ],
            "an exited terminal is no live agent"
        );
        assert_eq!(rows[0].workstream, "Lead Engineer");
        assert_eq!(rows[3].now(), Some("Push the branch now?"));
        assert_eq!(rows[3].session, None, "a terminal opens no session tab");

        let rows = workstream_rows(&inputs);
        assert_eq!(
            keys(&rows),
            [
                ("lead", RowState::Idle, 0),
                ("w1", RowState::Idle, 1),
                ("w2", RowState::NeedsYou, 0),
            ]
        );
        assert_eq!(
            rows[1].session.as_deref(),
            Some("new"),
            "ties keep the newest"
        );
    }

    #[test]
    fn a_workstream_shows_its_most_urgent_agent_and_an_empty_one_is_idle() {
        let workstreams = [
            Ws {
                id: "w1",
                title: "Table",
                branch: "b1",
            },
            Ws {
                id: "w9",
                title: "Quiet",
                branch: "b9",
            },
        ];
        let ptys = [pty("t1", "w1", PtyAgentState::AwaitingPermission)];
        let sessions = [session("s1", 2.0, None)];
        let inputs = Inputs {
            workstreams: &workstreams,
            live: &HashMap::new(),
            lead_session: None,
            ptys: &ptys,
            sessions: &sessions,
            settings: None,
        };
        let rows = workstream_rows(&inputs);
        assert_eq!(
            keys(&rows),
            [("w1", RowState::NeedsYou, 1), ("w9", RowState::Idle, 0)]
        );
        assert_eq!(
            rows[0].agent.as_ref().map(|a| a.harness.as_str()),
            Some("Claude Code")
        );
        assert_eq!(
            rows[0].agent.as_ref().and_then(|a| a.brand),
            Some(Brand::Claude),
            "claude's TUI engine is claude-code, and its row shows claude's mark"
        );
        assert_eq!(rows[1].agent, None);
        assert_eq!(rows[1].workstream, "Quiet");
    }

    #[test]
    fn now_is_the_question_while_it_asks_else_the_running_tool() {
        let mut agent = pty("t1", "w1", PtyAgentState::Working);
        agent.turn_started_at = Some(1.0);
        agent.activity = Some("Bash cargo test".into());
        let row = |state, question: Option<&str>| TableRow {
            key: "t1".into(),
            workstream_id: "w1".into(),
            workstream: "Table".into(),
            branch: "b".into(),
            lead: false,
            state,
            agent: Some(RowAgent::of(Source::Pty(&agent), None)),
            session: None,
            others: 0,
            question: question.map(str::to_string),
        };
        assert_eq!(row(RowState::Working, None).now(), Some("Bash cargo test"));
        assert_eq!(
            row(RowState::NeedsYou, Some("Ship it?")).now(),
            Some("Ship it?")
        );
        assert_eq!(row(RowState::NeedsYou, None).now(), Some("Bash cargo test"));
    }

    #[test]
    fn a_pty_agent_reads_its_status_and_turn_clock() {
        let mut agent = pty("t1", "w1", PtyAgentState::Working);
        agent.turn_started_at = Some(1_000.0);
        agent.activity = Some("Read src/lib.rs".into());
        agent.status.model = Some("opus".into());
        agent.status.context = Some(PtyAgentContext {
            tokens: 259_000,
            window: 1_000_000,
            percent: Some(25),
        });
        let row = RowAgent::of(Source::Pty(&agent), None);
        assert_eq!(row.model.as_deref(), Some("opus"));
        assert_eq!(row.turn_started_at, Some(1_000.0));
        assert_eq!(row.activity.as_deref(), Some("Read src/lib.rs"));
        assert_eq!(row.tasks, None);
        agent.tasks = Some(TaskProgress {
            done: 1,
            total: 3,
            active: Some("lint".into()),
        });
        let tasked = RowAgent::of(Source::Pty(&agent), None);
        assert_eq!(
            tasked.tasks, agent.tasks,
            "the server's task progress shows"
        );
        agent.turn_started_at = None;
        let idle = RowAgent::of(Source::Pty(&agent), None);
        assert_eq!(idle.activity, None, "a finished turn's tool isn't now");
        assert_eq!(
            row.context,
            Some(ContextUse {
                tokens: 259_000,
                window: 1_000_000,
                percent: 25
            }),
            "claude's own percent wins"
        );
    }

    #[test]
    fn a_session_shows_context_only_against_a_reported_window() {
        let mut active = session("s1", 1.0, Some("claude-opus-4-7[1m]"));
        assert_eq!(
            RowAgent::of(Source::Session(&active), None),
            RowAgent {
                title: None,
                harness: "Claude".into(),
                brand: Some(Brand::Claude),
                model: RowAgent::of(Source::Session(&active), None).model,
                activity: None,
                turn_started_at: None,
                tasks: None,
                context: None,
            },
            "an older server sends no glance"
        );
        active.glance = Some(SessionGlance {
            turn_started_at: Some(5.0),
            activity: Some("Bash cargo test".into()),
            context: Some(SessionContext {
                tokens: 259_000,
                window: None,
            }),
            tasks: Some(TaskProgress {
                done: 1,
                total: 4,
                active: Some("lint".into()),
            }),
        });
        let row = RowAgent::of(Source::Session(&active), None);
        assert_eq!(row.turn_started_at, Some(5.0));
        assert_eq!(row.activity.as_deref(), Some("Bash cargo test"));
        assert_eq!(row.tasks.map(|t| (t.done, t.total)), Some((1, 4)));
        assert_eq!(
            row.context, None,
            "no reported window, no guess from the [1m] model id"
        );
        if let Some(g) = active.glance.as_mut() {
            g.context = Some(SessionContext {
                tokens: 259_000,
                window: Some(1_000_000),
            });
        }
        assert_eq!(
            RowAgent::of(Source::Session(&active), None).context,
            Some(ContextUse {
                tokens: 259_000,
                window: 1_000_000,
                percent: 26
            })
        );
    }

    #[test]
    fn a_glance_event_patches_its_row_once() {
        let mut rows = vec![session("s1", 1.0, None), session("s2", 2.0, None)];
        let glance = SessionGlance {
            turn_started_at: Some(9.0),
            ..Default::default()
        };
        let event = |id: &str| RuntimeEvent::SessionGlance {
            session_id: id.into(),
            workstream_id: "w1".into(),
            glance: glance.clone(),
        };
        assert!(patch_glance(&mut rows, &event("s2")));
        assert_eq!(rows[1].glance, Some(glance.clone()));
        assert_eq!(rows[0].glance, None);
        assert!(
            !patch_glance(&mut rows, &event("s2")),
            "no change, no repaint"
        );
        assert!(!patch_glance(&mut rows, &event("gone")));
    }
}
