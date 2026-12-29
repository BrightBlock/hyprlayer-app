use hyprlayer_models::{
    AgentCaller, AgentTask, PermissionMode, PtyAgentStatus, PtyLaunchSession, TaskProgress,
};
use rusqlite::{OptionalExtension, Row, params};

use super::Db;
use crate::error::Result;

const COLUMNS: &str = "terminal_id, workstream_id, engine_id, launch, spawned_by, depth, mode, \
                       provider_session_id, title, working, resumes, last_reply, \
                       last_reply_stale, status, pending_tasks, tasks, exited";

/// A server-launched PTY agent as the next server needs it to resume one in place.
#[derive(Debug, Clone, PartialEq)]
pub struct PtyAgentRow {
    pub terminal_id: String,
    pub workstream_id: String,
    pub engine_id: String,
    /// The launch's settings; never a session id, a resume or a first prompt.
    pub launch: PtyLaunchSession,
    pub spawned_by: Option<AgentCaller>,
    pub depth: u32,
    /// The mode its identity was minted at, for one an agent spawned.
    pub mode: Option<PermissionMode>,
    pub provider_session_id: Option<String>,
    pub title: Option<String>,
    /// Mid-turn when last heard from, or resumed and still owed its nudge.
    pub working: bool,
    /// Restart resumes since it last finished a turn.
    pub resumes: u32,
    pub last_reply: Option<String>,
    pub last_reply_stale: bool,
    pub status: PtyAgentStatus,
    /// Background tasks started by this agent that had not finished yet.
    pub pending_tasks: Vec<AgentTask>,
    /// Its task list's progress when last heard from.
    pub tasks: Option<TaskProgress>,
    /// It exited on its own: a server restart leaves it down, and only a Restart or its
    /// spawner's message brings it back.
    pub exited: bool,
}

impl PtyAgentRow {
    /// Mid-turn or idle waiting on its own background tasks: counts as active for restart resume.
    pub fn needs_restart_resume(&self) -> bool {
        self.working || !self.pending_tasks.is_empty()
    }
}

/// What a live agent's change writes; `None` leaves the stored value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PtyAgentSync {
    pub provider_session_id: Option<String>,
    /// `None` keeps the stored title, unless `untitled`.
    pub title: Option<String>,
    /// A new conversation started: the stored title goes, for its own first prompt to replace.
    pub untitled: bool,
    pub working: bool,
    pub turn_done: bool,
    pub last_reply: Option<String>,
    pub last_reply_stale: bool,
    pub status: Option<PtyAgentStatus>,
    pub pending_tasks: Vec<AgentTask>,
    pub tasks: Option<TaskProgress>,
}

impl PtyAgentSync {
    pub fn active(&self) -> bool {
        self.working || !self.pending_tasks.is_empty()
    }
}

fn row(r: &Row) -> rusqlite::Result<PtyAgentRow> {
    let launch: String = r.get(3)?;
    let spawned_by: Option<String> = r.get(4)?;
    let mode: Option<String> = r.get(6)?;
    let status: Option<String> = r.get(13)?;
    let pending_tasks: Option<String> = r.get(14)?;
    let tasks: Option<String> = r.get(15)?;
    let mut status: PtyAgentStatus = status
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    status.controllable = false;
    Ok(PtyAgentRow {
        terminal_id: r.get(0)?,
        workstream_id: r.get(1)?,
        engine_id: r.get(2)?,
        launch: serde_json::from_str(&launch).unwrap_or_default(),
        spawned_by: spawned_by.and_then(|s| serde_json::from_str(&s).ok()),
        depth: r.get(5)?,
        mode: mode.as_deref().and_then(PermissionMode::try_parse),
        provider_session_id: r.get(7)?,
        title: r.get(8)?,
        working: r.get(9)?,
        resumes: r.get(10)?,
        last_reply: r.get(11)?,
        last_reply_stale: r.get(12)?,
        status,
        pending_tasks: pending_tasks
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        tasks: tasks.and_then(|s| serde_json::from_str(&s).ok()),
        exited: r.get(16)?,
    })
}

fn persisted_status_json(status: &PtyAgentStatus) -> Option<String> {
    let clean = PtyAgentStatus {
        controllable: false,
        ..status.clone()
    };
    serde_json::to_string(&clean).ok()
}

fn tasks_json(tasks: Option<&TaskProgress>) -> Option<String> {
    tasks.and_then(|t| serde_json::to_string(t).ok())
}

impl Db {
    /// A launch, or a resume of the same terminal, which keeps its turn state and resume count. The
    /// launch decides the task list: a resume keeps it, a fresh start has none.
    pub fn upsert_pty_agent(&self, agent: &PtyAgentRow) -> Result<()> {
        let launch = serde_json::to_string(&PtyLaunchSession {
            session_id: None,
            resume: false,
            first_prompt: None,
            ..agent.launch.clone()
        })
        .unwrap_or_default();
        let spawned_by = agent
            .spawned_by
            .as_ref()
            .and_then(|c| serde_json::to_string(c).ok());
        let status = persisted_status_json(&agent.status);
        let pending_tasks =
            serde_json::to_string(&agent.pending_tasks).unwrap_or_else(|_| "[]".into());
        let tasks = tasks_json(agent.tasks.as_ref());
        self.with(|conn| {
            conn.execute(
                "INSERT INTO pty_agents (terminal_id, workstream_id, engine_id, launch, spawned_by,
                                         depth, mode, provider_session_id, title, working, resumes,
                                         last_reply, last_reply_stale, status, pending_tasks, tasks,
                                         exited)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 0)
                 ON CONFLICT(terminal_id) DO UPDATE SET
                    launch = excluded.launch,
                    provider_session_id = COALESCE(excluded.provider_session_id, provider_session_id),
                    last_reply = excluded.last_reply,
                    status = COALESCE(excluded.status, status),
                    tasks = excluded.tasks,
                    exited = 0",
                params![
                    agent.terminal_id,
                    agent.workstream_id,
                    agent.engine_id,
                    launch,
                    spawned_by,
                    agent.depth,
                    agent.mode.map(PermissionMode::as_str),
                    agent.provider_session_id,
                    agent.title,
                    agent.working,
                    agent.resumes,
                    agent.last_reply,
                    agent.last_reply_stale,
                    status,
                    pending_tasks,
                    tasks,
                ],
            )?;
            Ok(())
        })
    }

    pub fn sync_pty_agent(&self, terminal_id: &str, sync: &PtyAgentSync) -> Result<()> {
        let status = sync.status.as_ref().and_then(persisted_status_json);
        let pending_tasks =
            serde_json::to_string(&sync.pending_tasks).unwrap_or_else(|_| "[]".into());
        let tasks = tasks_json(sync.tasks.as_ref());
        self.with(|conn| {
            conn.execute(
                "UPDATE pty_agents SET
                    provider_session_id = COALESCE(?2, provider_session_id),
                    title = CASE WHEN ?11 THEN NULL ELSE COALESCE(?3, title) END,
                    working = ?4,
                    resumes = CASE WHEN ?5 THEN 0 ELSE resumes END,
                    last_reply = ?6,
                    last_reply_stale = ?7,
                    status = COALESCE(?8, status),
                    pending_tasks = ?9,
                    tasks = ?10
                 WHERE terminal_id = ?1",
                params![
                    terminal_id,
                    sync.provider_session_id,
                    sync.title,
                    sync.working,
                    sync.turn_done,
                    sync.last_reply,
                    sync.last_reply_stale,
                    status,
                    pending_tasks,
                    tasks,
                    sync.untitled,
                ],
            )?;
            Ok(())
        })
    }

    /// Writes a transcript-rebuilt `last_reply` back to a stored row when none is persisted yet.
    pub fn set_pty_agent_last_reply(
        &self,
        terminal_id: &str,
        provider_session_id: &str,
        last_reply: &str,
    ) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE pty_agents SET last_reply = ?3
                 WHERE terminal_id = ?1 AND provider_session_id = ?2 AND last_reply IS NULL",
                params![terminal_id, provider_session_id, last_reply],
            )?;
            Ok(())
        })
    }

    /// Its process ended on its own: the row stays for a Restart, out of a restart's resume.
    pub fn mark_pty_agent_exited(&self, terminal_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE pty_agents SET exited = 1 WHERE terminal_id = ?1",
                params![terminal_id],
            )?;
            Ok(())
        })
    }

    /// An archived workstream's agents: nothing resumes them, so their rows go.
    pub fn delete_workstream_pty_agents(&self, workstream_id: &str) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut stmt = conn
                .prepare("DELETE FROM pty_agents WHERE workstream_id = ?1 RETURNING terminal_id")?;
            let ids = stmt.query_map(params![workstream_id], |r| r.get(0))?;
            ids.collect()
        })
    }

    pub fn delete_pty_agent(&self, terminal_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "DELETE FROM pty_agents WHERE terminal_id = ?1",
                params![terminal_id],
            )?;
            Ok(())
        })
    }

    pub fn pty_agent(&self, terminal_id: &str) -> Result<Option<PtyAgentRow>> {
        self.with(|conn| {
            conn.query_row(
                &format!("SELECT {COLUMNS} FROM pty_agents WHERE terminal_id = ?1"),
                params![terminal_id],
                row,
            )
            .optional()
        })
    }

    /// Shallowest first, so a spawner resumes before the agents it spawned.
    pub fn pty_agents(&self) -> Result<Vec<PtyAgentRow>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {COLUMNS} FROM pty_agents ORDER BY depth, terminal_id"
            ))?;
            let rows = stmt.query_map([], row)?;
            rows.collect()
        })
    }

    /// The agent holding a conversation in a workstream, so a second launch resuming it finds it.
    pub fn pty_agent_holding(
        &self,
        workstream_id: &str,
        engine_id: &str,
        provider_session_id: &str,
    ) -> Result<Option<PtyAgentRow>> {
        self.with(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {COLUMNS} FROM pty_agents
                     WHERE workstream_id = ?1 AND engine_id = ?2 AND provider_session_id = ?3
                     ORDER BY terminal_id LIMIT 1"
                ),
                params![workstream_id, engine_id, provider_session_id],
                row,
            )
            .optional()
        })
    }

    /// Counted before the launch, so a server that dies during it still counts the try.
    pub fn record_pty_resume(&self, terminal_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE pty_agents SET resumes = resumes + 1 WHERE terminal_id = ?1",
                params![terminal_id],
            )?;
            Ok(())
        })
    }
}
