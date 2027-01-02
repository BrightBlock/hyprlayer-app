//! PTY agents a server stop cut off, resumed in place: the same terminal id, workstream, title,
//! spawner and launch settings, on `--resume` of their own conversation.

use std::io::BufRead;
use std::path::{Path, PathBuf};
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
    ANTIGRAVITY_ENGINE, CLAUDE_ENGINE, CODEX_ENGINE, LAST_REPLY_BYTES, OPENCODE_ENGINE,
    is_cut_reply, truncate_last_reply,
};
use super::spawn::{SPAWN_COLS, SPAWN_ROWS};
use super::{AgentControlService, blocking, denied};
use crate::agent::{TerminalPaths, terminal_by_engine};
use crate::claude::driver::permission_mode_flag;
use crate::error::{CoreError, Result};
use crate::runtime::HyprlayerRuntime;
use crate::runtime::goals::OVERLAY_WAIT;
use crate::runtime::operation_locks::TerminalLock;
use crate::runtime::terminals::{
    LaunchAgentRequest, PtyLineage, ResumeInPlace, SessionExistsRequest,
};
use crate::store::{Db, PtyAgentRow, PtyAgentSync};
use crate::terminal::{PtySession, engines, text};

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
    Exited,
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
            Skip::Exited => "it exited on its own".into(),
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
    if row.exited {
        return Some(Skip::Exited);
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
        let terminal = self
            .runtime
            .workstream_locks
            .lock_terminal(terminal_id)
            .await;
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
                ResumeCause::Restart | ResumeCause::Reopen => Ok(Resumed::Skipped(skip)),
                _ => Err(denied(&format!(
                    "that agent cannot resume: {}",
                    skip.reason()
                ))),
            };
        }
        self.relaunch(&terminal, row, cause).await
    }

    /// A person's Restart: relaunches the agent in place, under the same id and spawner.
    pub async fn restart_pty_agent(&self, terminal_id: &str) -> Result<()> {
        let terminal = self
            .runtime
            .workstream_locks
            .lock_terminal(terminal_id)
            .await;
        let row = self
            .row(terminal_id)
            .await?
            .ok_or_else(|| denied("that agent keeps no conversation to restart"))?;
        // A stopped agent's tab only says it exited, so a refusal says why on the desktops.
        let stopped = self.runtime.pty_agents.snapshot(terminal_id).is_none();
        let restarted = self.restart(&terminal, row.clone()).await;
        if let Some(e) = restarted.as_ref().err().filter(|_| stopped) {
            notify_not_resumed(self.runtime, &row, &e.to_string(), None);
        }
        restarted
    }

    async fn restart(&self, terminal: &TerminalLock, row: PtyAgentRow) -> Result<()> {
        if let Some(skip) = self.skip(&row, &ResumeCause::User).await? {
            return Err(denied(&format!(
                "that agent cannot restart: {}",
                skip.reason()
            )));
        }
        self.end_running(terminal.terminal_id()).await?;
        self.relaunch(terminal, row, ResumeCause::User)
            .await
            .map(|_| ())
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
                    exited: row.exited && matches!(cause, ResumeCause::Reopen),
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

    /// Whether its conversation is there to resume: on disk, or, for an engine whose
    /// conversations the server can't find, the one its agent last reported.
    async fn resumable(&self, row: &PtyAgentRow) -> Result<bool> {
        let Some(session_id) = row.provider_session_id.clone() else {
            return Ok(false);
        };
        if !engines::checks_session_on_disk(&row.engine_id) {
            return Ok(true);
        }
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
    async fn relaunch(
        &self,
        terminal: &TerminalLock,
        mut row: PtyAgentRow,
        cause: ResumeCause,
    ) -> Result<Resumed> {
        let terminal_id = terminal.terminal_id();
        let user = matches!(cause, ResumeCause::User | ResumeCause::Reopen);
        let _slot = match &row.spawned_by {
            Some(parent) => {
                let seat = self.hold_lead_of(parent).await?;
                Some(
                    self.admit_child(seat, parent, "the agent that spawned it")
                        .await?,
                )
            }
            None => None,
        };
        // WHY: the CLIs' own folders can be slow or never answer, so they are read before the workstream's
        // lock, which an archive waits for. A Restart's row predates its kill, so its conversation can change.
        let (held, row, resume, found_reply) = loop {
            let resume = self.resumable(&row).await?;
            let found_reply = match resume {
                true => self.resolved_last_reply(&row).await,
                false => None,
            };
            let held = self
                .runtime
                .workstreams()
                .hold_unarchived(&row.workstream_id)
                .await?;
            let checked = row.provider_session_id;
            // WHY: an archive that failed while this waited has ended the agent and dropped its row.
            row = self.row(terminal_id).await?.ok_or_else(|| {
                denied("an archive of its workstream ended it, so there is nothing to resume")
            })?;
            if row.provider_session_id == checked {
                break (held, row, resume, found_reply);
            }
        };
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
            .filter(|_| resume || engines::assigns_session_id(&row.engine_id));
        let last_reply = row.last_reply.clone().filter(|_| resume).or(found_reply);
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
                resume_of: Some(ResumeInPlace {
                    row: match user {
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
                    },
                    held,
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
        let dirs = TranscriptDirs::of(self.runtime);
        let rows = blocking(move || {
            agents.flush_store();
            let rows = db.pty_agents()?;
            let mut stopped = Vec::new();
            for row in rows {
                if agents.snapshot(&row.terminal_id).is_some() {
                    continue;
                }
                let last_reply = resolve_row_last_reply(&db, &agents, &dirs, &row);
                let last_reply_stale =
                    last_reply.is_some() && (row.last_reply_stale || row.working);
                stopped.push(PtyAgent {
                    terminal_id: row.terminal_id,
                    workstream_id: row.workstream_id,
                    engine_id: row.engine_id,
                    state: PtyAgentState::Exited,
                    provider_session_id: row.provider_session_id,
                    activity: None,
                    actions: None,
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
                    stage: row.launch.stage,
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
        let dirs = TranscriptDirs::of(self.runtime);
        let db = self.runtime.db.clone();
        let row = row.clone();
        blocking(move || Ok(resolve_row_last_reply(&db, &agents, &dirs, &row)))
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
        let dirs = TranscriptDirs::of(self.runtime);
        let (db, row) = (self.runtime.db.clone(), row.clone());
        blocking(move || {
            let worktree = db
                .get_workstream(&row.workstream_id)?
                .map(|ws| ws.worktree_path);
            Ok(transcript_last_reply(
                &dirs,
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
    dirs: &TranscriptDirs,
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
    match rebuild_last_reply(dirs, worktree.as_deref(), &row.engine_id, sid) {
        Some(reply) => {
            if let Err(e) = db.set_pty_agent_last_reply(&row.terminal_id, sid, &reply) {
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
    dirs: &TranscriptDirs,
    worktree: Option<&str>,
    engine_id: &str,
    session_id: &str,
) -> Option<String> {
    transcript_last_reply(dirs, worktree, engine_id, session_id)
        .map(|reply| truncate_last_reply(&reply, LAST_REPLY_BYTES))
}

/// Where each engine keeps its conversations, as the runtime's paths name them.
#[derive(Clone)]
pub(crate) struct TranscriptDirs {
    home: PathBuf,
    claude_config_dir: PathBuf,
    codex_home: PathBuf,
    opencode_data_dir: PathBuf,
}

impl TranscriptDirs {
    pub(crate) fn of(runtime: &HyprlayerRuntime) -> Self {
        let paths = &runtime.paths;
        Self {
            home: runtime.environment.home_dir.clone(),
            claude_config_dir: paths.claude_config_dir.clone(),
            codex_home: paths.codex_home.clone(),
            opencode_data_dir: paths.opencode_data_dir.clone(),
        }
    }
}

/// The harness transcript's last reply, whole.
fn transcript_last_reply(
    dirs: &TranscriptDirs,
    worktree: Option<&str>,
    engine_id: &str,
    session_id: &str,
) -> Option<String> {
    let paths = TerminalPaths {
        home: &dirs.home,
        claude_config_dir: &dirs.claude_config_dir,
        codex_home: &dirs.codex_home,
        worktree,
    };
    let session_path =
        || terminal_by_engine(engine_id).and_then(|(_, t)| (t.session_path)(&paths, session_id));
    match engine_id {
        ANTIGRAVITY_ENGINE => {
            let path = antigravity::brain_transcript_path(&dirs.home, session_id);
            antigravity::latest_reply_from_transcript(&path)
        }
        CLAUDE_ENGINE => {
            let path = session_path()?;
            claude_last_reply_from_transcript(&path)
        }
        CODEX_ENGINE => crate::codex::rollout::last_reply(&session_path()?),
        OPENCODE_ENGINE => crate::opencode::store::last_reply(&dirs.opencode_data_dir, session_id),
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
            about: None,
            asking: None,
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
/// stored agent the stop cut off comes back, since a closed tab or a killed agent keeps no row and
/// one that exited on its own stays down. One cut off mid-turn resumes its turn; an idle one comes
/// back with none.
pub(crate) async fn resume_after_restart(runtime: &Weak<HyprlayerRuntime>) {
    let Some(rt) = runtime.upgrade() else {
        return;
    };
    let db = rt.db.clone();
    let rows = match blocking(move || db.pty_agents()).await {
        Ok(rows) => rows.into_iter().filter(|r| !r.exited).collect::<Vec<_>>(),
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
            Ok(Resumed::Live) | Ok(Resumed::Skipped(Skip::Idle | Skip::Exited)) => {}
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
