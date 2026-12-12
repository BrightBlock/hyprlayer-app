//! PTY agents a server stop cut off, resumed in place: the same terminal id, workstream, title,
//! spawner and launch settings, on `--resume` of their own conversation.

use std::io::BufRead;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use hyprlayer_models::{
    AgentTask, PermissionMode, PtyAgent, PtyAgentState, PtyAgentStatus, PtyLaunchSession,
    RuntimeEvent, UiRequest, WorkstreamStatus,
};
use tokio::time::Instant;

use super::antigravity;
use super::links::AgentLinks;
use super::notices::fenced;
use super::pty_agents::{
    is_cut_reply, truncate_last_reply, ANTIGRAVITY_ENGINE, CLAUDE_ENGINE, LAST_REPLY_BYTES,
};
use super::spawn::{SPAWN_COLS, SPAWN_ROWS};
use super::{blocking, denied, AgentControlService};
use crate::claude::driver::permission_mode_flag;
use crate::error::{CoreError, Result};
use crate::runtime::goals::OVERLAY_WAIT;
use crate::runtime::terminals::{
    claude_session_path, LaunchAgentRequest, PtyLineage, SessionExistsRequest,
};
use crate::runtime::HyprlayerRuntime;
use crate::store::{Db, PtyAgentRow, PtyAgentSync};
use crate::terminal::{text, PtySession};

/// Restart resumes an agent gets without finishing a turn before it stays exited.
pub(crate) const MAX_PTY_RESUMES: u32 = 3;
const STARTED_WAIT: Duration = Duration::from_secs(60);
const STARTED_POLL: Duration = Duration::from_millis(250);
const EXIT_WAIT: Duration = Duration::from_secs(10);
const EXIT_LINES: usize = 6;

/// Why a stored agent stays exited after a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Skip {
    /// It wasn't mid-turn, so it comes back with no first turn (`ResumeCause::Reopen`).
    Idle,
    Archived,
    NoConversation,
    Exhausted(u32),
    TooDeep {
        depth: u32,
        max: u32,
    },
}

impl Skip {
    fn reason(&self) -> String {
        match self {
            Skip::Idle => "it was idle".into(),
            Skip::Archived => "its workstream is archived".into(),
            Skip::NoConversation => "it never started a conversation to resume".into(),
            Skip::Exhausted(n) => format!(
                "the last {n} restart resumes never finished a turn, so it may be what stops the server"
            ),
            Skip::TooDeep { depth, max } => {
                format!("it is {depth} agents deep, past the Max depth of {max}")
            }
        }
    }
}

/// Whether a restart resumes a stored agent: only one cut off mid-turn or waiting on pending
/// background work, in a live workstream, with a conversation, under the depth limit and bound.
pub(crate) fn restart_skip(row: &PtyAgentRow, archived: bool, max_depth: u32) -> Option<Skip> {
    if archived {
        return Some(Skip::Archived);
    }
    if !row.needs_restart_resume() {
        return Some(Skip::Idle);
    }
    if row.provider_session_id.is_none() {
        return Some(Skip::NoConversation);
    }
    if row.resumes >= MAX_PTY_RESUMES {
        return Some(Skip::Exhausted(row.resumes));
    }
    if row.spawned_by.is_some() && row.depth > max_depth {
        return Some(Skip::TooDeep {
            depth: row.depth,
            max: max_depth,
        });
    }
    None
}

pub(crate) fn nudge_text() -> String {
    "[from hyprlayer]\n\nThe hyprlayer server restarted and stopped this agent mid-turn. \
     Carry on where you left off."
        .into()
}

pub(crate) fn background_nudge_text(tasks: &[AgentTask]) -> String {
    let mut labels: Vec<&str> = Vec::new();
    for task in tasks {
        let label = task.label.trim();
        if !label.is_empty() && !labels.contains(&label) {
            labels.push(label);
        }
    }
    let detail = match labels.len() {
        0 => String::new(),
        1..=4 => format!(" ({})", labels.join(", ")),
        n => format!(" ({}, +{} more)", labels[..4].join(", "), n - 4),
    };
    format!(
        "[from hyprlayer]\n\nThe hyprlayer server restarted while you were waiting on background \
         work{detail}; those tasks were stopped. Re-run what you still need and carry on."
    )
}

/// The spawn lineage of agents a stopped server left, so their spawners still own them.
pub(crate) fn restore_links(db: &Db, links: &AgentLinks) {
    match db.pty_agents() {
        Ok(rows) => {
            for row in rows {
                if let Some(parent) = row.spawned_by {
                    links.link(&row.terminal_id, parent, row.depth);
                }
            }
        }
        Err(e) => tracing::warn!("the PTY agents a previous server left are unreadable: {e}"),
    }
}

pub(crate) enum ResumeCause {
    Restart,
    /// A spawner's message, delivered as the resumed agent's first turn.
    Message(String),
    /// A person's Restart: no first turn, and the restart resume count starts over. With no
    /// conversation to resume, the agent starts fresh.
    User,
    /// A restart's agent that was idle: a server stop or crash closes no tab, so it comes back
    /// as a person's Restart would bring it.
    Reopen,
}

pub(crate) enum Resumed {
    Launched,
    /// Already running: something else resumed it first.
    Live,
    Skipped(Skip),
}

impl AgentControlService<'_> {
    /// Resumes a stored agent that isn't running, once: the terminal's resume lock makes a second
    /// caller find it live, and a closed tab's row is gone.
    pub(crate) async fn resume_pty(
        &self,
        terminal_id: &str,
        cause: ResumeCause,
    ) -> Result<Resumed> {
        let _resume = self.runtime.pty_resume_locks.acquire(terminal_id).await;
        if self.runtime.pty_agents.snapshot(terminal_id).is_some() {
            return Ok(Resumed::Live);
        }
        let row = self.stored(terminal_id).await?.ok_or_else(|| {
            denied("that agent's tab was closed or it ended, so there is nothing to resume")
        })?;
        if let Some(skip) = self.skip(&row, &cause).await? {
            if skip == Skip::Archived {
                self.runtime.pty_agents.forget(terminal_id);
            }
            return match cause {
                ResumeCause::Restart => Ok(Resumed::Skipped(skip)),
                _ => Err(denied(&format!(
                    "that agent cannot resume: {}",
                    skip.reason()
                ))),
            };
        }
        self.relaunch(row, cause).await
    }

    /// A person's Restart: relaunches the agent in place, under the same id and spawner.
    pub async fn restart_pty_agent(&self, terminal_id: &str) -> Result<()> {
        let _resume = self.runtime.pty_resume_locks.acquire(terminal_id).await;
        let row = self
            .row(terminal_id)
            .await?
            .ok_or_else(|| denied("that agent keeps no conversation to restart"))?;
        // A stopped agent's tab only says it exited, so a refusal says why on the desktops.
        let stopped = self.runtime.pty_agents.snapshot(terminal_id).is_none();
        let restarted = self.restart(terminal_id, row.clone()).await;
        if let Some(e) = restarted.as_ref().err().filter(|_| stopped) {
            notify_not_resumed(self.runtime, &row, &e.to_string(), None);
        }
        restarted
    }

    async fn restart(&self, terminal_id: &str, row: PtyAgentRow) -> Result<()> {
        if let Some(skip) = self.skip(&row, &ResumeCause::User).await? {
            return Err(denied(&format!(
                "that agent cannot restart: {}",
                skip.reason()
            )));
        }
        self.end_running(terminal_id).await?;
        self.relaunch(row, ResumeCause::User).await.map(|_| ())
    }

    /// Kills it and waits out its exit watcher, which would release a relaunch under the same id.
    async fn end_running(&self, terminal_id: &str) -> Result<()> {
        let Some(session) = self.runtime.terminals.get(terminal_id).await else {
            return Ok(());
        };
        session.kill();
        let deadline = Instant::now() + EXIT_WAIT;
        while self.runtime.terminals.get(terminal_id).await.is_some() {
            if Instant::now() > deadline {
                return Err(denied("it did not exit, so it was not restarted"));
            }
            tokio::time::sleep(STARTED_POLL).await;
        }
        Ok(())
    }

    /// Only a restart is held to `restart_skip`'s mid-turn and bound checks.
    async fn skip(&self, row: &PtyAgentRow, cause: &ResumeCause) -> Result<Option<Skip>> {
        let workstream = self.runtime.workstreams().find(&row.workstream_id).await?;
        let archived = workstream.status == WorkstreamStatus::Archived;
        let max_depth = self.runtime.settings.get().await.agent_control.max_depth;
        Ok(match cause {
            ResumeCause::Restart => restart_skip(row, archived, max_depth),
            _ => restart_skip(
                &PtyAgentRow {
                    working: true,
                    resumes: 0,
                    provider_session_id: row.provider_session_id.clone().or_else(|| {
                        matches!(cause, ResumeCause::User | ResumeCause::Reopen).then(String::new)
                    }),
                    ..row.clone()
                },
                archived,
                max_depth,
            ),
        })
    }

    async fn on_disk(&self, row: &PtyAgentRow) -> Result<bool> {
        let Some(session_id) = row.provider_session_id.clone() else {
            return Ok(false);
        };
        self.runtime
            .terminals()
            .session_exists(SessionExistsRequest {
                workstream_id: row.workstream_id.clone(),
                engine_id: row.engine_id.clone(),
                session_id,
            })
            .await
    }

    /// Launches a stored agent under its own id; the caller holds its resume lock.
    async fn relaunch(&self, row: PtyAgentRow, cause: ResumeCause) -> Result<Resumed> {
        let user = matches!(cause, ResumeCause::User | ResumeCause::Reopen);
        let _slot = match &row.spawned_by {
            Some(parent) => Some(
                self.admit_child(parent, "the agent that spawned it")
                    .await?,
            ),
            None => None,
        };
        let resume = self.on_disk(&row).await?;
        if !resume && !user {
            self.runtime.pty_agents.forget(&row.terminal_id);
            return Err(denied(&format!(
                "its conversation {} is no longer on disk",
                row.provider_session_id.as_deref().unwrap_or_default()
            )));
        }
        // Only claude starts a new conversation under an id we name.
        let session_id = row
            .provider_session_id
            .clone()
            .filter(|_| resume || row.engine_id == "claude-code");
        let last_reply = if !resume {
            None
        } else if row.last_reply.is_some() {
            row.last_reply.clone()
        } else {
            self.resolved_last_reply(&row).await
        };
        let mut status = row.status.clone();
        if !resume {
            status.context = None;
        }
        let last_reply_stale =
            resume && last_reply.is_some() && (row.last_reply_stale || row.working);
        let row = PtyAgentRow {
            provider_session_id: session_id.clone(),
            last_reply,
            last_reply_stale,
            status,
            tasks: row.tasks.clone().filter(|_| resume),
            ..row
        };
        let terminal_id = row.terminal_id.as_str();
        if !user {
            let (db, id) = (self.runtime.db.clone(), terminal_id.to_string());
            blocking(move || db.record_pty_resume(&id)).await?;
        }
        let (cols, rows) = self
            .runtime
            .terminals
            .agent_fit()
            .unwrap_or((SPAWN_COLS, SPAWN_ROWS));
        let mode = row.mode.unwrap_or(match row.launch.bypass {
            true => PermissionMode::BypassPermissions,
            false => PermissionMode::Default,
        });
        let lineage = row.spawned_by.clone().map(|parent| PtyLineage {
            parent,
            depth: row.depth,
            mode,
        });
        // A child stored before every spawn named its mode.
        let launched_mode = row.launch.permission_mode.clone().or_else(|| {
            row.spawned_by
                .is_some()
                .then(|| permission_mode_flag(mode).to_string())
        });
        // The bar's picks since launch, as a tab's Restart keeps them; a child keeps its spawner's mode.
        let picked = &row.status;
        let permission_mode = match row.spawned_by {
            Some(_) => launched_mode,
            None => picked.permission_mode.clone().or(launched_mode),
        };
        let model = picked.model.clone().or_else(|| row.launch.model.clone());
        let effort = picked.effort.clone().or_else(|| row.launch.effort.clone());
        let (_, launched) = self
            .runtime
            .terminals()
            .launch_agent(LaunchAgentRequest {
                workstream_id: row.workstream_id.clone(),
                engine_id: row.engine_id.clone(),
                session: PtyLaunchSession {
                    session_id,
                    resume,
                    permission_mode,
                    model,
                    effort,
                    ..row.launch.clone()
                },
                cols,
                rows,
                lineage,
                resume_of: Some(match user {
                    true => PtyAgentRow {
                        resumes: 0,
                        working: false,
                        pending_tasks: Vec::new(),
                        ..row.clone()
                    },
                    false => PtyAgentRow {
                        resumes: row.resumes + 1,
                        ..row.clone()
                    },
                }),
            })
            .await?;
        tracing::info!(
            "terminal {terminal_id}: {} {} in place ({} of {MAX_PTY_RESUMES})",
            if resume { "resumed" } else { "started" },
            row.engine_id,
            row.resumes + 1
        );
        let agents = self.runtime.pty_agents.clone();
        if let Some(title) = row.title.clone() {
            agents.set_title(terminal_id, title);
        }
        if row.spawned_by.is_some() {
            let _ = self.runtime.events.send(RuntimeEvent::UiRequested {
                request: UiRequest::OpenTerminalTab {
                    workstream_id: row.workstream_id.clone(),
                    terminal_id: terminal_id.to_string(),
                    engine_id: row.engine_id.clone(),
                    provider_session_id: launched.provider_session_id.clone(),
                    bypass: row.launch.bypass,
                },
            });
        }
        let Some(snapshot) = agents.snapshot(terminal_id) else {
            return Err(denied("it exited as soon as it was resumed"));
        };
        let text = match cause {
            ResumeCause::Restart if row.working => Some(nudge_text()),
            ResumeCause::Restart => Some(background_nudge_text(&row.pending_tasks)),
            ResumeCause::Message(text) => Some(text),
            ResumeCause::User | ResumeCause::Reopen => None,
        };
        if let Some(text) = text {
            super::spawn::send_first_prompt(agents, terminal_id, text);
        }
        watch_start(self.runtime.handle.clone(), row, snapshot.session);
        Ok(Resumed::Launched)
    }

    /// A stored agent's row, when it isn't running.
    pub(crate) async fn stored(&self, terminal_id: &str) -> Result<Option<PtyAgentRow>> {
        if self.runtime.pty_agents.snapshot(terminal_id).is_some() {
            return Ok(None);
        }
        self.row(terminal_id).await
    }

    async fn row(&self, terminal_id: &str) -> Result<Option<PtyAgentRow>> {
        let (agents, db, id) = (
            self.runtime.pty_agents.clone(),
            self.runtime.db.clone(),
            terminal_id.to_string(),
        );
        blocking(move || {
            agents.flush_store();
            db.pty_agent(&id)
        })
        .await
    }

    /// Stored agents that aren't running, as the list verbs show one: exited.
    pub async fn list_stopped_pty_agents(&self) -> Result<Vec<PtyAgent>> {
        let (agents, db) = (self.runtime.pty_agents.clone(), self.runtime.db.clone());
        let home = self.runtime.environment.home_dir.clone();
        let claude_config_dir = self.runtime.paths.claude_config_dir.clone();
        let rows = blocking(move || {
            agents.flush_store();
            let rows = db.pty_agents()?;
            let mut stopped = Vec::new();
            for row in rows {
                if agents.snapshot(&row.terminal_id).is_some() {
                    continue;
                }
                let last_reply =
                    resolve_row_last_reply(&db, &agents, &home, &claude_config_dir, &row);
                let last_reply_stale =
                    last_reply.is_some() && (row.last_reply_stale || row.working);
                stopped.push(PtyAgent {
                    terminal_id: row.terminal_id,
                    workstream_id: row.workstream_id,
                    engine_id: row.engine_id,
                    state: PtyAgentState::Exited,
                    provider_session_id: row.provider_session_id,
                    activity: None,
                    last_reply,
                    last_reply_stale,
                    spawned_by: row.spawned_by,
                    hooked: true,
                    title: row.title,
                    status: PtyAgentStatus {
                        controllable: false,
                        ..row.status
                    },
                    turn_started_at: None,
                    tasks: row.tasks,
                });
            }
            Ok(stopped)
        })
        .await?;
        Ok(rows)
    }

    pub(crate) async fn resolved_last_reply(&self, row: &PtyAgentRow) -> Option<String> {
        if let Some(reply) = &row.last_reply {
            return Some(reply.clone());
        }
        let agents = self.runtime.pty_agents.clone();
        let home = self.runtime.environment.home_dir.clone();
        let claude_config_dir = self.runtime.paths.claude_config_dir.clone();
        let db = self.runtime.db.clone();
        let row = row.clone();
        blocking(move || {
            Ok(resolve_row_last_reply(
                &db,
                &agents,
                &home,
                &claude_config_dir,
                &row,
            ))
        })
        .await
        .ok()
        .flatten()
    }

    /// `resolved_last_reply`, read back whole from the transcript when the store holds it cut.
    pub(crate) async fn whole_last_reply(&self, row: &PtyAgentRow) -> Option<String> {
        let kept = self.resolved_last_reply(row).await;
        let Some(session_id) = row
            .provider_session_id
            .clone()
            .filter(|_| kept.as_deref().is_some_and(is_cut_reply))
        else {
            return kept;
        };
        let home = self.runtime.environment.home_dir.clone();
        let claude_config_dir = self.runtime.paths.claude_config_dir.clone();
        let (db, row) = (self.runtime.db.clone(), row.clone());
        blocking(move || {
            let worktree = db
                .get_workstream(&row.workstream_id)?
                .map(|ws| ws.worktree_path);
            Ok(transcript_last_reply(
                &home,
                &claude_config_dir,
                worktree.as_deref(),
                &row.engine_id,
                &session_id,
            ))
        })
        .await
        .ok()
        .flatten()
        .or(kept)
    }

    /// Leaves it exited, says why to its spawner and the desktops, and stops retrying it.
    async fn not_resumed(&self, row: &PtyAgentRow, reason: &str) {
        report_not_resumed(self.runtime, row, reason, None).await;
        let (db, id) = (self.runtime.db.clone(), row.terminal_id.clone());
        let settled = blocking(move || {
            db.sync_pty_agent(
                &id,
                &PtyAgentSync {
                    working: false,
                    ..Default::default()
                },
            )
        })
        .await;
        if let Err(e) = settled {
            tracing::warn!("terminal {}: may be retried: {e}", row.terminal_id);
        }
    }
}

/// Rebuilds a stopped row's `lastReply` at most once: writes any found reply back to SQLite and
/// caches empty transcripts in memory so repeated `list_stopped_pty_agents` calls do no disk I/O.
fn resolve_row_last_reply(
    db: &Db,
    agents: &super::pty_agents::PtyAgents,
    home: &Path,
    claude_config_dir: &Path,
    row: &PtyAgentRow,
) -> Option<String> {
    if let Some(reply) = &row.last_reply {
        return Some(reply.clone());
    }
    let sid = row.provider_session_id.as_deref()?;
    if agents.is_empty_reply_cached(&row.terminal_id, sid) {
        return None;
    }
    let worktree = db
        .get_workstream(&row.workstream_id)
        .ok()
        .flatten()
        .map(|ws| ws.worktree_path);
    match rebuild_last_reply(
        home,
        claude_config_dir,
        worktree.as_deref(),
        &row.engine_id,
        sid,
    ) {
        Some(reply) => {
            if let Err(e) = db.set_pty_agent_last_reply(&row.terminal_id, &reply) {
                tracing::warn!(
                    "terminal {}: rebuilt last_reply was not cached: {e}",
                    row.terminal_id
                );
            }
            Some(reply)
        }
        None => {
            agents.cache_empty_reply(row.terminal_id.clone(), sid.to_string());
            None
        }
    }
}

/// Rebuilds a capped `lastReply` from the harness transcript on disk when the store holds none.
pub(crate) fn rebuild_last_reply(
    home: &Path,
    claude_config_dir: &Path,
    worktree: Option<&str>,
    engine_id: &str,
    session_id: &str,
) -> Option<String> {
    transcript_last_reply(home, claude_config_dir, worktree, engine_id, session_id)
        .map(|reply| truncate_last_reply(&reply, LAST_REPLY_BYTES))
}

/// The harness transcript's last reply, whole.
fn transcript_last_reply(
    home: &Path,
    claude_config_dir: &Path,
    worktree: Option<&str>,
    engine_id: &str,
    session_id: &str,
) -> Option<String> {
    match engine_id {
        ANTIGRAVITY_ENGINE => {
            let path = antigravity::brain_transcript_path(home, session_id);
            antigravity::latest_reply_from_transcript(&path)
        }
        CLAUDE_ENGINE => {
            let path = claude_session_path(claude_config_dir, worktree, session_id)?;
            claude_last_reply_from_transcript(&path)
        }
        _ => None,
    }
}

/// Reads the latest non-empty top-level assistant text from a Claude Code session `.jsonl`.
pub(crate) fn claude_last_reply_from_transcript(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut buf = Vec::new();
    let mut last: Option<String> = None;
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf).ok()? == 0 {
            break;
        }
        if memchr::memmem::find(&buf, b"\"assistant\"").is_none() {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&buf) else {
            continue;
        };
        if v.get("isSidechain").and_then(serde_json::Value::as_bool) == Some(true)
            || v.get("type").and_then(serde_json::Value::as_str) != Some("assistant")
        {
            continue;
        }
        let text = match v.get("message").and_then(|m| m.get("content")) {
            Some(serde_json::Value::String(s)) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            Some(serde_json::Value::Array(blocks)) => {
                let parts: Vec<&str> = blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(serde_json::Value::as_str) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(serde_json::Value::as_str))
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .collect();
                (!parts.is_empty()).then(|| parts.join("\n"))
            }
            _ => None,
        };
        if let Some(text) = text {
            last = Some(text);
        }
    }
    last
}

/// `printed` is what the terminal showed last, if that says why.
async fn report_not_resumed(
    rt: &HyprlayerRuntime,
    row: &PtyAgentRow,
    reason: &str,
    printed: Option<&str>,
) {
    let name = row.title.as_deref().unwrap_or(&row.engine_id);
    notify_not_resumed(rt, row, reason, printed);
    let Some(parent) = row.spawned_by.clone() else {
        return;
    };
    let project = match rt.workstreams().find(&row.workstream_id).await {
        Ok(ws) => ws.project_path,
        Err(_) => return,
    };
    rt.agent_control().report_to(
        parent,
        project,
        not_resumed_report(&row.terminal_id, name, reason, printed),
    );
}

fn notify_not_resumed(
    rt: &HyprlayerRuntime,
    row: &PtyAgentRow,
    reason: &str,
    printed: Option<&str>,
) {
    let name = row.title.as_deref().unwrap_or(&row.engine_id);
    tracing::warn!("terminal {}: not resumed: {reason}", row.terminal_id);
    let _ = rt.events.send(RuntimeEvent::UiRequested {
        request: UiRequest::Notify {
            workstream_id: row.workstream_id.clone(),
            title: format!("{name} was not resumed"),
            body: match printed {
                Some(printed) => format!("It stays exited: {reason}, printing: {printed}."),
                None => format!("It stays exited: {reason}."),
            },
            session_id: None,
            terminal_id: Some(row.terminal_id.clone()),
            from_lead: false,
        },
    });
}

fn not_resumed_report(id: &str, name: &str, reason: &str, printed: Option<&str>) -> String {
    let report = format!(
        "terminal {id} ({name}) was not resumed after the hyprlayer server restart: {reason}"
    );
    match printed {
        Some(printed) => format!("{report}, printing:\n\n{}", fenced("", printed)),
        None => report,
    }
}

/// A resume that dies as it starts (a conversation claude can't load) says so, with its last lines.
fn watch_start(runtime: Weak<HyprlayerRuntime>, row: PtyAgentRow, session: Arc<PtySession>) {
    tokio::spawn(async move {
        let deadline = Instant::now() + STARTED_WAIT;
        loop {
            let Some(rt) = runtime.upgrade() else {
                return;
            };
            match rt.pty_agents.snapshot(&row.terminal_id) {
                Some(now) if now.agent.state != PtyAgentState::Starting => return,
                Some(_) if Instant::now() > deadline => return,
                Some(_) => {}
                None if rt.coordinator.is_stopped() => return,
                None => {
                    let cols = session.size().1.into();
                    let tail = text::tail(&session.scrollback_bytes(), cols, EXIT_LINES);
                    let tail = tail.trim();
                    let printed = Some(tail).filter(|t| !t.is_empty());
                    report_not_resumed(&rt, &row, "it exited as soon as it was resumed", printed)
                        .await;
                    return;
                }
            }
            drop(rt);
            tokio::time::sleep(STARTED_POLL).await;
        }
    });
}

/// After a restart, once a client's environment is back so binaries resolve as they did: every
/// stored agent comes back, since a closed tab or a killed agent keeps no row. One cut off
/// mid-turn resumes its turn; an idle one comes back with none.
pub(crate) async fn resume_after_restart(runtime: &Weak<HyprlayerRuntime>) {
    let Some(rt) = runtime.upgrade() else {
        return;
    };
    let db = rt.db.clone();
    let rows = match blocking(move || db.pty_agents()).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("could not read the PTY agents the last server stopped: {e}");
            return;
        }
    };
    if rows.is_empty() {
        return;
    }
    let mut arrived = rt.overlay_arrived.subscribe();
    drop(rt);
    if tokio::time::timeout(OVERLAY_WAIT, arrived.wait_for(|arrived| *arrived))
        .await
        .is_err()
    {
        tracing::info!(
            "no client environment within {OVERLAY_WAIT:?}; resuming PTY agents without it"
        );
    }
    let Some(rt) = runtime.upgrade() else {
        return;
    };
    let control = rt.agent_control();
    let max_depth = rt.settings.get().await.agent_control.max_depth;
    let (mut due, mut resumed) = (0, 0);
    for row in rows {
        let archived = match rt.workstreams().find(&row.workstream_id).await {
            Ok(ws) => ws.status == WorkstreamStatus::Archived,
            Err(CoreError::WorkstreamNotFound { .. }) => true,
            Err(e) => {
                tracing::warn!(
                    "terminal {}: not checked for a resume: {e}",
                    row.terminal_id
                );
                continue;
            }
        };
        let cause = match restart_skip(&row, archived, max_depth) {
            None => Ok(ResumeCause::Restart),
            Some(Skip::Idle) => Ok(ResumeCause::Reopen),
            Some(skip) => Err(skip),
        };
        let outcome = match cause {
            Err(skip) => Ok(Resumed::Skipped(skip)),
            Ok(cause) => {
                due += 1;
                control.resume_pty(&row.terminal_id, cause).await
            }
        };
        match outcome {
            Ok(Resumed::Launched) => resumed += 1,
            Ok(Resumed::Live) | Ok(Resumed::Skipped(Skip::Idle)) => {}
            // Its tab was closed while the server waited for a client.
            Err(_) if matches!(control.row(&row.terminal_id).await, Ok(None)) => {}
            Ok(Resumed::Skipped(Skip::Archived)) => rt.pty_agents.forget(&row.terminal_id),
            Ok(Resumed::Skipped(skip)) => control.not_resumed(&row, &skip.reason()).await,
            // The try is counted, so a resume that keeps failing runs out like one that keeps dying.
            Err(e) => report_not_resumed(&rt, &row, &format!("its resume failed: {e}"), None).await,
        }
    }
    tracing::info!("brought back {resumed} of {due} PTY agent(s) the last server left");
}

#[cfg(test)]
mod tests {
    use hyprlayer_models::AgentCaller;

    use super::*;

    fn row(working: bool) -> PtyAgentRow {
        PtyAgentRow {
            terminal_id: "t1".into(),
            workstream_id: "ws".into(),
            engine_id: "claude-code".into(),
            launch: PtyLaunchSession::default(),
            spawned_by: Some(AgentCaller::Session {
                session_id: "lead".into(),
            }),
            depth: 1,
            mode: None,
            provider_session_id: Some("p1".into()),
            title: None,
            working,
            resumes: 0,
            last_reply: None,
            last_reply_stale: false,
            status: Default::default(),
            pending_tasks: Vec::new(),
            tasks: None,
        }
    }

    #[test]
    fn only_an_agent_cut_off_mid_turn_or_waiting_on_background_work_resumes() {
        assert_eq!(restart_skip(&row(true), false, 3), None);
        assert_eq!(restart_skip(&row(false), false, 3), Some(Skip::Idle));
        let mut waiting = row(false);
        waiting.pending_tasks = vec![AgentTask {
            id: "b1".into(),
            label: "cargo test".into(),
        }];
        assert_eq!(restart_skip(&waiting, false, 3), None);
        assert!(background_nudge_text(&waiting.pending_tasks)
            .contains("waiting on background work (cargo test); those tasks were stopped."));
        assert!(background_nudge_text(&[])
            .contains("waiting on background work; those tasks were stopped."));
    }

    #[test]
    fn an_archived_workstream_wins_over_everything() {
        assert_eq!(restart_skip(&row(true), true, 3), Some(Skip::Archived));
        assert_eq!(restart_skip(&row(false), true, 3), Some(Skip::Archived));
    }

    #[test]
    fn resumes_stop_at_the_bound() {
        let mut tried = row(true);
        tried.resumes = MAX_PTY_RESUMES - 1;
        assert_eq!(restart_skip(&tried, false, 3), None);
        tried.resumes = MAX_PTY_RESUMES;
        assert_eq!(
            restart_skip(&tried, false, 3),
            Some(Skip::Exhausted(MAX_PTY_RESUMES))
        );
    }

    #[test]
    fn a_lowered_depth_limit_keeps_a_deep_agent_exited() {
        let mut deep = row(true);
        deep.depth = 3;
        assert_eq!(
            restart_skip(&deep, false, 2),
            Some(Skip::TooDeep { depth: 3, max: 2 })
        );
        // A desktop's own launch has no spawner, so no depth applies.
        deep.spawned_by = None;
        assert_eq!(restart_skip(&deep, false, 2), None);
    }

    #[cfg(unix)]
    mod guard {
        use std::path::Path;
        use std::time::Duration;

        use hyprlayer_models::{PtyAgentState, PtyLaunchSession};

        use super::super::super::test_runtime;
        use super::super::{ResumeCause, Resumed};
        use crate::claude::memory::{canonical, project_key};
        use crate::runtime::terminals::{CloseTerminalRequest, LaunchAgentRequest};
        use crate::runtime::HyprlayerRuntime;
        use crate::store::{NewWorkstream, PtyAgentRow, WorktreeMode};

        const SID: &str = "conv-1";

        /// A claude that records each launch's argv, then stays up.
        fn stub(root: &Path) -> String {
            use std::os::unix::fs::PermissionsExt;
            let path = root.join("claude-stub");
            let log = root.join("launches");
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\necho \"$@\" >> '{}'\nexec sleep 30\n",
                    log.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.display().to_string()
        }

        /// A stored agent cut off mid-turn, its conversation on disk, its engine the stub.
        async fn stored_agent(rt: &HyprlayerRuntime, root: &Path) -> String {
            let command = stub(root);
            rt.settings
                .update(|s| {
                    let engine = s
                        .multiplexer
                        .engines
                        .iter_mut()
                        .find(|e| e.id == "claude-code")
                        .unwrap();
                    engine.command = command;
                    engine.args = Vec::new();
                })
                .await
                .unwrap();
            let worktree = root.join("wt");
            std::fs::create_dir_all(&worktree).unwrap();
            let worktree = worktree.display().to_string();
            let ws = rt
                .db
                .insert_workstream(NewWorkstream {
                    project_path: root.display().to_string(),
                    title: "t".into(),
                    slug: "t-1".into(),
                    branch: "feat".into(),
                    worktree_path: worktree.clone(),
                    base_branch: "origin/main".into(),
                    worktree_mode: WorktreeMode::Isolated,
                })
                .unwrap();
            let transcripts = rt
                .paths
                .claude_config_dir
                .join("projects")
                .join(project_key(&canonical(Path::new(&worktree))));
            std::fs::create_dir_all(&transcripts).unwrap();
            std::fs::write(transcripts.join(format!("{SID}.jsonl")), "").unwrap();
            rt.db
                .upsert_pty_agent(&PtyAgentRow {
                    terminal_id: "t1".into(),
                    workstream_id: ws.id,
                    engine_id: "claude-code".into(),
                    launch: PtyLaunchSession::default(),
                    spawned_by: None,
                    depth: 0,
                    mode: None,
                    provider_session_id: Some(SID.into()),
                    title: Some("Long task".into()),
                    working: true,
                    resumes: 0,
                    last_reply: None,
                    last_reply_stale: false,
                    status: Default::default(),
                    pending_tasks: Vec::new(),
                    tasks: None,
                })
                .unwrap();
            "t1".into()
        }

        async fn eventually(check: impl Fn() -> bool) -> bool {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            while !check() {
                if tokio::time::Instant::now() > deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            true
        }

        fn launches(root: &Path) -> Vec<String> {
            std::fs::read_to_string(root.join("launches"))
                .map(|t| t.lines().map(str::to_string).collect())
                .unwrap_or_default()
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_restart_and_a_message_racing_to_resume_launch_it_once() {
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            let id = stored_agent(&rt, root.path()).await;
            let control = rt.agent_control();

            let (restart, message) = tokio::join!(
                control.resume_pty(&id, ResumeCause::Restart),
                control.resume_pty(&id, ResumeCause::Message("carry on".into())),
            );
            let outcomes = [restart.unwrap(), message.unwrap()];
            let launched = outcomes
                .iter()
                .filter(|o| matches!(o, Resumed::Launched))
                .count();
            let live = outcomes
                .iter()
                .filter(|o| matches!(o, Resumed::Live))
                .count();
            assert_eq!((launched, live), (1, 1));

            let started = eventually(|| !launches(root.path()).is_empty()).await;
            assert!(started, "the stub never launched");
            tokio::time::sleep(Duration::from_millis(300)).await;
            let argv = launches(root.path());
            assert_eq!(argv.len(), 1, "one process for the conversation: {argv:?}");
            assert!(argv[0].contains(&format!("--resume {SID}")), "{argv:?}");
            let snapshot = rt.pty_agents.snapshot(&id).expect("live under its own id");
            assert_ne!(snapshot.agent.state, PtyAgentState::Exited);
            assert_eq!(snapshot.agent.title.as_deref(), Some("Long task"));

            // A third caller, after it is up, finds it live and launches nothing.
            assert!(matches!(
                control.resume_pty(&id, ResumeCause::Restart).await.unwrap(),
                Resumed::Live
            ));
            rt.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_desktop_resuming_the_conversation_replaces_the_stored_agent() {
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            let id = stored_agent(&rt, root.path()).await;
            let ws = rt.db.pty_agent(&id).unwrap().unwrap().workstream_id;
            let (_, launched) = rt
                .terminals()
                .launch_agent(LaunchAgentRequest {
                    workstream_id: ws,
                    engine_id: "claude-code".into(),
                    session: PtyLaunchSession {
                        session_id: Some(SID.into()),
                        resume: true,
                        ..Default::default()
                    },
                    cols: 80,
                    rows: 24,
                    lineage: None,
                    resume_of: None,
                })
                .await
                .unwrap();
            assert_ne!(launched.terminal_id, id);
            assert!(rt.db.pty_agent(&id).unwrap().is_none());
            assert!(rt
                .agent_control()
                .resume_pty(&id, ResumeCause::Restart)
                .await
                .is_err());
            assert!(eventually(|| launches(root.path()).len() == 1).await);
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(launches(root.path()).len(), 1);
            rt.shutdown().await;
        }

        /// A tab's Restart closes nothing first: the launch resuming the conversation replaces the
        /// agent that holds it, and takes what that conversation showed.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_desktop_resume_keeps_the_conversations_reply_tasks_and_title() {
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            let id = stored_agent(&rt, root.path()).await;
            let row = rt.db.pty_agent(&id).unwrap().unwrap();
            let tasks = hyprlayer_models::TaskProgress {
                done: 1,
                total: 2,
                active: None,
            };
            rt.db
                .upsert_pty_agent(&PtyAgentRow {
                    working: false,
                    last_reply: Some("ok2".into()),
                    tasks: Some(tasks.clone()),
                    ..row.clone()
                })
                .unwrap();
            let (_, launched) = rt
                .terminals()
                .launch_agent(LaunchAgentRequest {
                    workstream_id: row.workstream_id,
                    engine_id: "claude-code".into(),
                    session: PtyLaunchSession {
                        session_id: Some(SID.into()),
                        resume: true,
                        ..Default::default()
                    },
                    cols: 80,
                    rows: 24,
                    lineage: None,
                    resume_of: None,
                })
                .await
                .unwrap();
            let agent = rt.pty_agents.snapshot(&launched.terminal_id).unwrap().agent;
            assert_eq!(agent.last_reply.as_deref(), Some("ok2"));
            assert_eq!(agent.tasks, Some(tasks));
            assert_eq!(agent.title.as_deref(), Some("Long task"));
            rt.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_restart_resumes_under_the_claude_config_dir_or_starts_fresh() {
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            assert_ne!(
                rt.paths.claude_config_dir,
                rt.environment.home_dir.join(".claude")
            );
            let id = stored_agent(&rt, root.path()).await;
            let control = rt.agent_control();

            control.restart_pty_agent(&id).await.unwrap();
            assert!(eventually(|| launches(root.path()).len() == 1).await);

            std::fs::remove_dir_all(rt.paths.claude_config_dir.join("projects")).unwrap();
            control.restart_pty_agent(&id).await.unwrap();
            assert!(eventually(|| launches(root.path()).len() == 2).await);

            let argv = launches(root.path());
            assert!(argv[0].contains(&format!("--resume {SID}")), "{argv:?}");
            assert!(argv[1].contains(&format!("--session-id {SID}")), "{argv:?}");
            assert!(!argv[1].contains("--resume"), "{argv:?}");
            assert!(rt.pty_agents.snapshot(&id).is_some());
            rt.shutdown().await;
        }

        /// A server shutdown or crash closes no tab: an idle agent comes back in its own
        /// conversation, on the model its bar picked, owed no turn and counting no resume.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn an_open_tab_comes_back_after_a_server_restart() {
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            let id = stored_agent(&rt, root.path()).await;
            let row = rt.db.pty_agent(&id).unwrap().unwrap();
            rt.db.delete_pty_agent(&id).unwrap();
            rt.db
                .upsert_pty_agent(&PtyAgentRow {
                    working: false,
                    launch: PtyLaunchSession {
                        model: Some("haiku".into()),
                        ..Default::default()
                    },
                    status: hyprlayer_models::PtyAgentStatus {
                        model: Some("claude-sonnet-5-5".into()),
                        ..Default::default()
                    },
                    ..row
                })
                .unwrap();
            rt.overlay_arrived.send_replace(true);
            super::super::resume_after_restart(&rt.handle).await;
            assert!(eventually(|| launches(root.path()).len() == 1).await);
            let argv = launches(root.path());
            assert!(argv[0].contains(&format!("--resume {SID}")), "{argv:?}");
            assert!(argv[0].contains("--model claude-sonnet-5-5"), "{argv:?}");
            let snapshot = rt.pty_agents.snapshot(&id).expect("back under its own id");
            assert!(
                !snapshot.prompt_owed,
                "an idle agent gets no carry-on nudge"
            );
            assert_eq!(rt.db.pty_agent(&id).unwrap().unwrap().resumes, 0);
            rt.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_closed_tab_is_never_resumed() {
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            let id = stored_agent(&rt, root.path()).await;
            rt.terminals()
                .close(CloseTerminalRequest {
                    terminal_id: id.clone(),
                })
                .await
                .unwrap();
            assert!(rt.db.pty_agent(&id).unwrap().is_none());
            let control = rt.agent_control();
            assert!(control.resume_pty(&id, ResumeCause::Restart).await.is_err());
            assert!(launches(root.path()).is_empty());
            rt.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_message_to_a_closed_agent_says_it_was_closed() {
            use hyprlayer_models::{AgentCaller, Harness, PermissionMode};

            use super::super::super::AgentIdentity;
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            let id = stored_agent(&rt, root.path()).await;
            let ws_id = rt.db.pty_agent(&id).unwrap().unwrap().workstream_id;
            let ws = rt.db.get_workstream(&ws_id).unwrap().unwrap();
            let lead = AgentIdentity {
                caller: AgentCaller::Session {
                    session_id: "lead".into(),
                },
                workstream_id: ws.id.clone(),
                project_path: ws.project_path.clone(),
                depth: 0,
                parent: None,
                launch_mode: Some(PermissionMode::Auto),
                report_only: false,
                harness: Some(Harness::Claude),
                lead: true,
            };
            let control = rt.agent_control();
            control.check_terminal(&lead, &id).await.unwrap();

            rt.terminals()
                .close(CloseTerminalRequest {
                    terminal_id: id.clone(),
                })
                .await
                .unwrap();
            let refused = control.check_terminal(&lead, &id).await.unwrap_err();
            assert!(refused.to_string().contains("was closed"), "{refused}");
            let never = control.check_terminal(&lead, "never-existed").await;
            assert!(never
                .unwrap_err()
                .to_string()
                .contains("not a running PTY agent"));
            rt.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn an_archived_workstream_drops_the_agent_unlaunched() {
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            let id = stored_agent(&rt, root.path()).await;
            let ws = rt.db.pty_agent(&id).unwrap().unwrap().workstream_id;
            rt.db
                .with(|conn| {
                    conn.execute(
                        "UPDATE workstreams SET status = 'archived' WHERE id = ?1",
                        [&ws],
                    )
                })
                .unwrap();
            let outcome = rt
                .agent_control()
                .resume_pty(&id, ResumeCause::Restart)
                .await
                .unwrap();
            assert!(matches!(
                outcome,
                Resumed::Skipped(super::super::Skip::Archived)
            ));
            rt.pty_agents.flush_store();
            assert!(rt.db.pty_agent(&id).unwrap().is_none());
            assert!(launches(root.path()).is_empty());
            rt.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn an_antigravity_agent_persists_captures_and_resumes_by_conversation_id() {
            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            let command = stub(root.path());
            rt.settings
                .update(|s| {
                    let engine = s
                        .multiplexer
                        .engines
                        .iter_mut()
                        .find(|e| e.id == "antigravity")
                        .unwrap();
                    engine.command = command;
                    engine.args = Vec::new();
                })
                .await
                .unwrap();
            let worktree = root.path().join("wt-agy");
            std::fs::create_dir_all(&worktree).unwrap();
            let ws = rt
                .db
                .insert_workstream(NewWorkstream {
                    project_path: root.path().display().to_string(),
                    title: "agy".into(),
                    slug: "agy-1".into(),
                    branch: "feat-agy".into(),
                    worktree_path: worktree.display().to_string(),
                    base_branch: "origin/main".into(),
                    worktree_mode: WorktreeMode::Isolated,
                })
                .unwrap();

            // Launch fresh: Antigravity must persist a PtyAgentRow even before a conversation exists.
            let (_, launched) = rt
                .terminals()
                .launch_agent(LaunchAgentRequest {
                    workstream_id: ws.id.clone(),
                    engine_id: "antigravity".into(),
                    session: PtyLaunchSession::default(),
                    cols: 120,
                    rows: 32,
                    lineage: None,
                    resume_of: None,
                })
                .await
                .unwrap();
            assert!(eventually(|| launches(root.path()).len() == 1).await);

            // Simulate conversation creation on disk + session id captured mid-turn.
            let conv_id = "agy-conv-42";
            let brain = rt
                .environment
                .home_dir
                .join(".gemini")
                .join("antigravity-cli")
                .join("brain")
                .join(conv_id);
            std::fs::create_dir_all(&brain).unwrap();
            assert!(rt
                .pty_agents
                .claim_captured_session_id(&launched.terminal_id, conv_id.into()));
            rt.pty_agents.flush_store();
            let stored = rt
                .db
                .pty_agent(&launched.terminal_id)
                .unwrap()
                .expect("antigravity row persisted");
            assert_eq!(stored.provider_session_id.as_deref(), Some(conv_id));

            // Restart in place: must relaunch with `--conversation <id>`.
            rt.agent_control()
                .restart_pty_agent(&launched.terminal_id)
                .await
                .unwrap();
            assert!(eventually(|| launches(root.path()).len() == 2).await);
            let argv = launches(root.path());
            assert!(
                argv[1].contains(&format!("--conversation {conv_id}")),
                "{argv:?}"
            );
            assert_eq!(
                rt.pty_agents
                    .snapshot(&launched.terminal_id)
                    .and_then(|s| s.agent.provider_session_id)
                    .as_deref(),
                Some(conv_id)
            );
            rt.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn stopped_and_resumed_agents_keep_last_reply_and_status_across_restart() {
            use hyprlayer_models::{
                AgentCaller, AgentControlLevel, AgentStatusReport, Harness, PermissionMode,
                PtyAgentContext, PtyAgentStatus, WaitUntil,
            };

            use super::super::super::AgentIdentity;

            let root = tempfile::tempdir().unwrap();
            let rt = test_runtime(root.path()).await;
            rt.settings
                .update(|s| s.agent_control.level = AgentControlLevel::Full)
                .await
                .unwrap();
            let id = stored_agent(&rt, root.path()).await;
            let row = rt.db.pty_agent(&id).unwrap().unwrap();
            let ws = rt.db.get_workstream(&row.workstream_id).unwrap().unwrap();

            // Write an assistant reply to Claude's session jsonl, leaving DB last_reply empty
            // so stopped listing and wait_pty_agent must rebuild it from the transcript.
            let transcript = rt
                .paths
                .claude_config_dir
                .join("projects")
                .join(project_key(&canonical(Path::new(&ws.worktree_path))))
                .join(format!("{SID}.jsonl"));
            std::fs::write(
                &transcript,
                concat!(
                    r#"{"type":"user","message":{"role":"user","content":"check status"}}"#,
                    "\n",
                    r#"{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"sidechain noise"}]}}"#,
                    "\n",
                    r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"rebuilt claude reply"}]}}"#,
                    "\n",
                ),
            )
            .unwrap();
            let saved_status = PtyAgentStatus {
                model: Some("claude-opus-5-5".into()),
                effort: Some("high".into()),
                permission_mode: Some("acceptEdits".into()),
                planning: false,
                context: Some(PtyAgentContext {
                    tokens: 42_000,
                    window: 200_000,
                    percent: Some(21),
                }),
                controllable: false,
            };
            rt.db
                .sync_pty_agent(
                    &id,
                    &crate::store::PtyAgentSync {
                        working: false,
                        status: Some(saved_status.clone()),
                        ..Default::default()
                    },
                )
                .unwrap();

            let stopped = rt.agent_control().list_stopped_pty_agents().await.unwrap();
            assert_eq!(stopped.len(), 1);
            assert_eq!(
                stopped[0].last_reply.as_deref(),
                Some("rebuilt claude reply")
            );
            assert!(!stopped[0].last_reply_stale);
            assert_eq!(stopped[0].status, saved_status);

            let caller = AgentIdentity {
                caller: AgentCaller::Session {
                    session_id: "lead".into(),
                },
                workstream_id: ws.id.clone(),
                project_path: ws.project_path.clone(),
                depth: 0,
                parent: None,
                launch_mode: Some(PermissionMode::Auto),
                report_only: false,
                harness: Some(Harness::Claude),
                lead: true,
            };
            let waited = rt
                .agent_control()
                .wait_pty_agent(&caller, &id, WaitUntil::Exited, 5_000)
                .await
                .unwrap();
            assert_eq!(waited.state, "exited");
            assert_eq!(waited.last_reply.as_deref(), Some("rebuilt claude reply"));
            assert!(!waited.last_reply_stale);

            // Resume it: live list_pty_agents keeps status & lastReply immediately, and an empty
            // startup statusLine report while Starting must not wipe persisted model/context.
            rt.agent_control()
                .resume_pty(&id, ResumeCause::User)
                .await
                .unwrap();
            rt.pty_agents
                .report_status(&id, AgentStatusReport::default());
            let snap = rt.pty_agents.snapshot(&id).unwrap();
            assert_eq!(
                snap.agent.last_reply.as_deref(),
                Some("rebuilt claude reply")
            );
            assert_eq!(snap.agent.status.model.as_deref(), Some("claude-opus-5-5"));
            assert_eq!(snap.agent.status.effort.as_deref(), Some("high"));
            assert_eq!(
                snap.agent.status.permission_mode.as_deref(),
                Some("acceptEdits")
            );
            assert_eq!(snap.agent.status.context, saved_status.context);

            rt.shutdown().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn claude_background_task_waiter_resumes_with_task_nudge_and_completed_stays_idle() {
            use hyprlayer_models::{AgentSignal, AgentTask};

            let root = tempfile::tempdir().unwrap();
            let rt1 = super::super::super::test_runtime_hooked(root.path()).await;
            let id = stored_agent(&rt1, root.path()).await;
            let base = rt1.db.pty_agent(&id).unwrap().unwrap();
            let ws = rt1.db.get_workstream(&base.workstream_id).unwrap().unwrap();
            let transcript = rt1
                .paths
                .claude_config_dir
                .join("projects")
                .join(project_key(&canonical(Path::new(&ws.worktree_path))))
                .join(format!("{SID}.jsonl"));

            // Replace stub with one that answers `--version`, paints claude's ready box, and logs stdin.
            let stub_path = root.path().join("claude-stub");
            let log = root.path().join("launches");
            let stdin_log = root.path().join("stdin.log");
            std::fs::write(
                &stub_path,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.340 (Claude Code)'; exit 0; fi\necho \"$@\" >> '{}'\nprintf '────────────────────\\r\\n❯ \\r\\n────────────────────\\r\\n'\nexec cat > '{}'\n",
                    log.display(),
                    stdin_log.display()
                ),
            )
            .unwrap();

            // Launch live Claude agent, report background Bash + Monitor tasks, then Stop (Idle).
            rt1.agent_control()
                .resume_pty(&id, ResumeCause::User)
                .await
                .unwrap();
            assert!(eventually(|| !launches(root.path()).is_empty()).await);
            rt1.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "SessionStart".into(),
                    session_id: Some(SID.into()),
                    ..Default::default()
                },
            );
            rt1.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "UserPromptSubmit".into(),
                    ..Default::default()
                },
            );
            rt1.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "PostToolUse".into(),
                    tool_name: Some("Bash".into()),
                    task_started: Some(AgentTask {
                        id: "b-cargo".into(),
                        label: "cargo clippy".into(),
                    }),
                    ..Default::default()
                },
            );
            rt1.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "PostToolUse".into(),
                    tool_name: Some("Monitor".into()),
                    task_started: Some(AgentTask {
                        id: "m-ci".into(),
                        label: "Monitor: CI checks".into(),
                    }),
                    ..Default::default()
                },
            );
            rt1.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "Stop".into(),
                    last_assistant_message: Some("Waiting for background checks.".into()),
                    ..Default::default()
                },
            );
            rt1.pty_agents.server_stopping();

            let persisted = rt1.db.pty_agent(&id).unwrap().unwrap();
            assert!(!persisted.working);
            assert_eq!(persisted.pending_tasks.len(), 2);
            assert_eq!(
                persisted.last_reply.as_deref(),
                Some("Waiting for background checks.")
            );
            assert_eq!(super::super::restart_skip(&persisted, false, 3), None);
            rt1.shutdown().await;
            drop(rt1);

            // Real restart: open a fresh runtime on the same data dir and run resume_after_restart.
            let rt2 = super::super::super::test_runtime_hooked(root.path()).await;
            let _ = rt2.overlay_arrived.send(true);
            super::super::resume_after_restart(&rt2.handle).await;

            assert!(
                eventually(|| launches(root.path()).len() >= 2).await,
                "launches={:?} snap={:?} row={:?}",
                launches(root.path()),
                rt2.pty_agents.snapshot(&id).map(|s| s.agent),
                rt2.db.pty_agent(&id)
            );
            // Send SessionStart so send_first_prompt pastes the background-work nudge into the stub.
            rt2.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "SessionStart".into(),
                    session_id: Some(SID.into()),
                    ..Default::default()
                },
            );
            assert!(
                eventually(|| {
                    std::fs::read_to_string(&stdin_log).is_ok_and(|s| {
                        s.contains("waiting on background work (cargo clippy, Monitor: CI checks)")
                            && s.contains("Re-run what you still need and carry on.")
                    })
                })
                .await,
                "claude background waiter must receive the background-work nudge"
            );

            // Now simulate a new task that completes via <task-notification> in the transcript
            // before Stop -> pending_tasks clears and restart_skip returns Skip::Idle.
            rt2.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "UserPromptSubmit".into(),
                    ..Default::default()
                },
            );
            rt2.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "PostToolUse".into(),
                    tool_name: Some("Bash".into()),
                    task_started: Some(AgentTask {
                        id: "b-done".into(),
                        label: "cargo test".into(),
                    }),
                    ..Default::default()
                },
            );
            let notif = serde_json::json!({
                "type": "queue-operation",
                "operation": "enqueue",
                "content": "<task-notification>\n<task-id>b-done</task-id>\n<status>completed</status>\n</task-notification>"
            });
            std::fs::write(&transcript, format!("{notif}\n")).unwrap();
            rt2.pty_agents.apply(
                &id,
                &AgentSignal {
                    event: "Stop".into(),
                    transcript_path: Some(transcript.display().to_string()),
                    last_assistant_message: Some("All green.".into()),
                    ..Default::default()
                },
            );
            assert!(
                eventually(|| {
                    rt2.pty_agents.flush_store();
                    rt2.db
                        .pty_agent(&id)
                        .ok()
                        .flatten()
                        .is_some_and(|r| !r.working && r.pending_tasks.is_empty())
                })
                .await,
                "completed task notification cleared pending_tasks"
            );
            let done_row = rt2.db.pty_agent(&id).unwrap().unwrap();
            assert_eq!(
                super::super::restart_skip(&done_row, false, 3),
                Some(super::super::Skip::Idle)
            );
            rt2.shutdown().await;
        }
    }

    #[test]
    fn no_conversation_means_nothing_to_resume() {
        let mut fresh = row(true);
        fresh.provider_session_id = None;
        assert_eq!(restart_skip(&fresh, false, 3), Some(Skip::NoConversation));
    }

    #[test]
    fn claude_last_reply_from_transcript_skips_sidechains_and_keeps_the_reply_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conv.jsonl");
        let long = (0..120)
            .map(|i| format!("line {i:03}: detailed report from claude session"))
            .collect::<Vec<_>>()
            .join("\n");
        let lines = [
            serde_json::json!({
                "type": "assistant",
                "message": { "content": [{ "type": "text", "text": long }] }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "isSidechain": true,
                "message": { "content": [{ "type": "text", "text": "subagent text" }] }
            })
            .to_string(),
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let reply = claude_last_reply_from_transcript(&path).expect("reply rebuilt");
        assert_eq!(reply, long, "the transcript's reply comes back whole");
        let capped = truncate_last_reply(&reply, LAST_REPLY_BYTES);
        assert!(capped.len() <= LAST_REPLY_BYTES);
        assert!(capped.contains("line 000:"));
        assert!(capped.ends_with(&format!("\n…(truncated, {} bytes total)", long.len())));
    }

    #[tokio::test]
    async fn list_stopped_pty_agents_persists_rebuilt_reply_and_caches_empty_transcript() {
        let root = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime(root.path()).await;
        let ws = rt
            .db
            .insert_workstream(crate::store::NewWorkstream {
                project_path: root.path().display().to_string(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: root.path().display().to_string(),
                base_branch: "origin/main".into(),
                worktree_mode: hyprlayer_models::WorktreeMode::Inplace,
            })
            .unwrap();

        let brain = antigravity::brain_transcript_path(&rt.environment.home_dir, "conv-cache");
        std::fs::create_dir_all(brain.parent().unwrap()).unwrap();
        std::fs::write(
            &brain,
            "{\"type\":\"PLANNER_RESPONSE\",\"source\":\"MODEL\",\"content\":\"cached reply\"}\n",
        )
        .unwrap();

        let mut with_reply = row(false);
        with_reply.terminal_id = "t-rebuilt".into();
        with_reply.workstream_id = ws.id.clone();
        with_reply.engine_id = ANTIGRAVITY_ENGINE.into();
        with_reply.provider_session_id = Some("conv-cache".into());
        with_reply.last_reply = None;
        rt.db.upsert_pty_agent(&with_reply).unwrap();

        let mut empty_row = row(false);
        empty_row.terminal_id = "t-empty".into();
        empty_row.workstream_id = ws.id;
        empty_row.engine_id = ANTIGRAVITY_ENGINE.into();
        empty_row.provider_session_id = Some("conv-empty".into());
        empty_row.last_reply = None;
        rt.db.upsert_pty_agent(&empty_row).unwrap();

        let first = rt.agent_control().list_stopped_pty_agents().await.unwrap();
        assert_eq!(
            first
                .iter()
                .find(|a| a.terminal_id == "t-rebuilt")
                .and_then(|a| a.last_reply.as_deref()),
            Some("cached reply")
        );
        // The rebuilt reply was persisted to SQLite, so removing the transcript still returns it.
        std::fs::remove_file(&brain).unwrap();
        assert_eq!(
            rt.db
                .pty_agent("t-rebuilt")
                .unwrap()
                .unwrap()
                .last_reply
                .as_deref(),
            Some("cached reply")
        );
        let second = rt.agent_control().list_stopped_pty_agents().await.unwrap();
        assert_eq!(
            second
                .iter()
                .find(|a| a.terminal_id == "t-rebuilt")
                .and_then(|a| a.last_reply.as_deref()),
            Some("cached reply")
        );
        assert!(rt.pty_agents.is_empty_reply_cached("t-empty", "conv-empty"));

        rt.shutdown().await;
    }
}
