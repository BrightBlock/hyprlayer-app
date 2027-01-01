use std::collections::HashSet;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, ToSql, Transaction, params};
use serde::{Deserialize, Serialize};

use super::lead_handoffs::{self, LeadHandoff, another_lead_sits};
use super::lead_threads::record_lead_message_read;
use super::partial_replies::drop_reply_pieces;
use super::session_event_codec::{decode_raw_event, encode_raw_event};
use super::{Db, now_ms};
use crate::agent::Harness;
use crate::chat_agent::ChatAgentSnapshot;
use crate::claude::{ExitOutcome, PermissionMode, SessionEvent, SessionState};
use crate::codex::PriorTurns;
use crate::error::{CoreError, Result};
use crate::pipeline::{self, Stage};

use hyprlayer_models::agent_control::AgentCaller;
use hyprlayer_models::session::ClientRef;
pub use hyprlayer_models::session::{
    LogCursor, PermissionModeOrigin, Session, SessionAgentHelpers, SessionLogEntry, SessionOrigin,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredEvent {
    pub seq: f64,
    pub kind: String,
    pub payload: String,
    pub created_at: f64,
}

impl TryFrom<StoredEvent> for SessionLogEntry {
    type Error = CoreError;

    fn try_from(stored: StoredEvent) -> Result<Self> {
        if !stored.created_at.is_finite() {
            return Err(CoreError::SessionEventDecode {
                detail: format!("seq {} carries a non-finite createdAt", stored.seq),
            });
        }
        Ok(SessionLogEntry {
            seq: stored.seq as i64,
            kind: stored.kind,
            event: decode_raw_event(&stored.payload)?,
            created_at: stored.created_at,
        })
    }
}

pub fn decode_session_log(session_id: &str, rows: Vec<StoredEvent>) -> Vec<SessionLogEntry> {
    rows.into_iter()
        .filter_map(|stored| {
            let seq = stored.seq;
            match SessionLogEntry::try_from(stored) {
                Ok(entry) => Some(entry),
                Err(err) => {
                    tracing::warn!("session {session_id}: skipping event {seq}: {err}");
                    None
                }
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStop {
    pub seq: i64,
    pub client_message_id: Option<String>,
}

pub struct NewSession {
    pub id: String,
    pub workstream_id: String,
    pub stage: Stage,
    pub harness: Harness,
    pub cwd: String,
    /// The user's text before `compose_prompt` wrapped it.
    pub first_input: Option<String>,
}

struct UnlaunchedRow {
    id: String,
    stage: String,
    origin: SessionOrigin,
    first_turn: Option<String>,
    first_input: Option<String>,
    prompt_stored: bool,
}

/// A start's first turn as it was composed, so a failure can record it and a retry resend it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FirstTurnRecord {
    pub text: String,
    pub prompt_name: Option<String>,
    pub client_message_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}

/// What a start writes with its row.
pub struct SessionStart<'a> {
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub permission_mode: Option<PermissionMode>,
    pub permission_mode_origin: Option<PermissionModeOrigin>,
    pub agent_key: Option<&'a str>,
    pub agent_name: Option<&'a str>,
    pub agent_snapshot: Option<&'a str>,
    pub allow_network: bool,
    pub first_turn: &'a FirstTurnRecord,
    pub origin: SessionOrigin,
    pub parent_session_id: Option<&'a str>,
    pub lead: bool,
    /// The Lead this one takes over from, for a Lead.
    pub takes_over: Option<&'a str>,
}

/// What a session's title is generated from.
pub struct SessionTitleSource {
    pub workstream_id: String,
    pub input: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) enum FieldOp<T> {
    #[default]
    Unchanged,
    Set(T),
    Clear,
}

#[derive(Debug, Clone)]
pub(crate) enum HeldRelease {
    Any(String),
    NonLetter(String),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SessionRowMutation {
    pub provider_session_id: FieldOp<String>,
    pub model: FieldOp<String>,
    pub state: FieldOp<SessionState>,
    pub cost_usd: FieldOp<f64>,
    pub ended_at: FieldOp<f64>,
    pub exit_summary: FieldOp<String>,
    pub clear_orphans: bool,
    pub ends_reply: bool,
    pub reads: Option<HeldRelease>,
}

#[derive(Debug, Default)]
pub(crate) struct Rewinds {
    pub any: bool,
    pub kept: PriorTurns,
    pub removed: HashSet<String>,
    pub owed: Vec<PriorTurns>,
}

pub(crate) struct AskedRewind {
    pub session_id: String,
    pub cutoff: i64,
    pub waiting: Vec<String>,
}

pub(crate) struct Rewind {
    pub removed: Vec<StoredEvent>,
    pub stops: Vec<SessionStop>,
    pub boundary: SessionEvent,
    pub applied: ApplySessionEventOutcome,
}

/// Kinds whose commit advances `sessions.rev`. Migration 11 backfilled all but `exited`, which a
/// viewer with no stream would otherwise never be told of.
pub(crate) const REV_KINDS: [&str; 5] = [
    "userMessage",
    "assistantText",
    "toolResult",
    "rewound",
    "exited",
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ApplySessionEventOutcome {
    /// `rev` is the session's new rev when this row advanced it.
    Applied {
        rev: Option<u64>,
        created_at: f64,
    },
    AlreadyApplied {
        created_at: f64,
    },
}

impl ApplySessionEventOutcome {
    /// The row's `created_at`, which a client's cursor names it by.
    pub(crate) fn created_at(&self) -> f64 {
        match self {
            Self::Applied { created_at, .. } | Self::AlreadyApplied { created_at } => *created_at,
        }
    }
}

/// One page of raw rows; `last` is the final row read, decodable or not.
pub(crate) struct SessionLogPage {
    pub entries: Vec<SessionLogEntry>,
    pub last: Option<(i64, f64)>,
    pub remaining: u32,
    /// A backward page's first raw row, while rows before it remain.
    pub earlier: Option<(i64, f64)>,
}

/// Where a page starts: the rows after a seq, or the newest rows before one.
#[derive(Debug, Clone, Copy)]
pub(crate) enum PageFrom {
    After(Option<i64>),
    Before(Option<i64>),
}

struct SetBuilder<'a> {
    session_id: &'a str,
    clauses: Vec<String>,
    values: Vec<Box<dyn ToSql>>,
}

impl<'a> SetBuilder<'a> {
    fn new(session_id: &'a str) -> Self {
        Self {
            session_id,
            clauses: Vec::new(),
            values: Vec::new(),
        }
    }

    fn set<T: ToSql + 'static>(&mut self, column: &str, value: T) {
        self.values.push(Box::new(value));
        self.clauses
            .push(format!("{column} = ?{}", self.values.len()));
    }

    fn clear(&mut self, column: &str) {
        self.clauses.push(format!("{column} = NULL"));
    }

    fn apply(self, tx: &Transaction<'_>) -> rusqlite::Result<()> {
        if self.clauses.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "UPDATE sessions SET {} WHERE id = ?{}",
            self.clauses.join(", "),
            self.values.len() + 1
        );
        let mut params: Vec<&dyn ToSql> = self.values.iter().map(|v| v.as_ref()).collect();
        params.push(&self.session_id);
        tx.execute(&sql, params.as_slice())?;
        Ok(())
    }
}

fn apply_row_mutation(
    tx: &Transaction<'_>,
    session_id: &str,
    mutation: &SessionRowMutation,
) -> rusqlite::Result<()> {
    let mut builder = SetBuilder::new(session_id);
    match &mutation.provider_session_id {
        FieldOp::Unchanged => {}
        FieldOp::Set(v) => builder.set("claude_session_id", v.clone()),
        FieldOp::Clear => builder.clear("claude_session_id"),
    }
    match &mutation.model {
        FieldOp::Unchanged => {}
        FieldOp::Set(v) => builder.set("model", v.clone()),
        FieldOp::Clear => builder.clear("model"),
    }
    match &mutation.state {
        FieldOp::Unchanged => {}
        FieldOp::Set(v) => builder.set("state", v.as_str()),
        FieldOp::Clear => builder.clear("state"),
    }
    match &mutation.cost_usd {
        FieldOp::Unchanged => {}
        FieldOp::Set(v) => builder.set("cost_usd", *v),
        FieldOp::Clear => builder.clear("cost_usd"),
    }
    match &mutation.ended_at {
        FieldOp::Unchanged => {}
        FieldOp::Set(v) => builder.set("ended_at", *v),
        FieldOp::Clear => builder.clear("ended_at"),
    }
    match &mutation.exit_summary {
        FieldOp::Unchanged => {}
        FieldOp::Set(v) => builder.set("exit_summary", v.clone()),
        FieldOp::Clear => builder.clear("exit_summary"),
    }
    builder.apply(tx)?;
    if mutation.clear_orphans {
        tx.execute(
            "DELETE FROM orphan_pids WHERE session_id = ?1",
            params![session_id],
        )?;
    }
    if mutation.ends_reply {
        drop_reply_pieces(tx, session_id)?;
    }
    Ok(())
}

const COLS: &str = "id, workstream_id, stage, harness, claude_session_id, cwd, state, model, \
                    cost_usd, started_at, ended_at, exit_summary, title, archived_at, \
                    origin, parent_session_id, effort, requested_permission_mode, \
                    agent_key, agent_name, permission_mode_origin, agent_snapshot, allow_network, \
                    (SELECT e.kind FROM session_events e
                      WHERE e.session_id = sessions.id
                        AND (e.kind IN ('userMessage', 'turnDone')
                             OR (e.kind = 'commandLifecycle'
                                 AND json_extract(e.payload, '$.state') = 'started'
                                 AND json_extract(e.payload, '$.cause.kind') = 'message'))
                      ORDER BY e.seq DESC LIMIT 1) AS last_turn_kind, \
                    (SELECT e.created_at FROM session_events e WHERE e.session_id = sessions.id
                      ORDER BY e.seq DESC LIMIT 1) AS last_active_at, \
                    (SELECT json_object('id', g.id, 'status', g.status, 'step', g.step,
                                        'pauseReason', g.pause_reason, 'iteration', g.iteration,
                                        'maxIterations', g.max_iterations)
                       FROM goals g
                      WHERE g.session_id = sessions.id AND g.status IN ('running', 'paused')
                      ORDER BY g.started_at DESC LIMIT 1) AS goal_brief";

const UNANSWERED_WAKES: &str = "CASE WHEN EXISTS (SELECT 1 FROM session_events e
                                     WHERE e.session_id = sessions.id AND e.kind = 'turnDone'
                                       AND e.seq > sessions.restart_wake_seq)
                          THEN 0 ELSE sessions.restart_wakes END";

/// `TurnDone` persists `Running`, so a live idle harness is told apart by its log.
fn is_working(state: SessionState, last_turn_kind: Option<&str>) -> bool {
    match state {
        SessionState::Starting
        | SessionState::AwaitingPermission
        | SessionState::AwaitingQuestion => true,
        SessionState::Running => matches!(last_turn_kind, Some("userMessage" | "commandLifecycle")),
        _ => false,
    }
}

pub(super) const LEAD_ORIGIN: &str = "lead";

pub struct LeadLink {
    pub id: String,
    pub harness: Harness,
    pub workstream_id: String,
    pub lead: bool,
    pub spawn_parent: Option<String>,
    pub started_at: f64,
}

fn row_to_session(row: &Row<'_>) -> rusqlite::Result<Session> {
    let state = SessionState::parse(&row.get::<_, String>("state")?);
    let origin: String = row.get("origin")?;
    let last_turn_kind: Option<String> = row.get("last_turn_kind")?;
    let goal_brief: Option<String> = row.get("goal_brief")?;
    let stage = Stage::parse(&row.get::<_, String>("stage")?);
    let requested_permission_mode = row
        .get::<_, Option<String>>("requested_permission_mode")?
        .and_then(|m| PermissionMode::try_parse(&m));
    let agent_key: Option<String> = row.get("agent_key")?;
    let permission_mode_origin = agent_key.as_ref().and_then(|_| {
        row.get::<_, Option<String>>("permission_mode_origin")
            .ok()
            .flatten()
            .and_then(|o| PermissionModeOrigin::try_parse(&o))
    });
    let agent_snapshot: Option<String> = row.get("agent_snapshot")?;
    let agent_helpers = agent_snapshot
        .as_deref()
        .and_then(|raw| serde_json::from_str::<ChatAgentSnapshot>(raw).ok())
        .filter(ChatAgentSnapshot::validate)
        .map(|snap| snap.session_helpers());
    Ok(Session {
        id: row.get("id")?,
        workstream_id: row.get("workstream_id")?,
        stage,
        harness: Harness::parse(&row.get::<_, String>("harness")?),
        provider_session_id: row.get("claude_session_id")?,
        cwd: row.get("cwd")?,
        state,
        model: row.get("model")?,
        cost_usd: row.get("cost_usd")?,
        started_at: row.get("started_at")?,
        ended_at: row.get("ended_at")?,
        exit_summary: row.get("exit_summary")?,
        title: row.get("title")?,
        preview: None,
        archived_at: row.get("archived_at")?,
        working: is_working(state, last_turn_kind.as_deref()),
        last_active_at: row.get("last_active_at")?,
        goal: goal_brief
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok()),
        origin: SessionOrigin::parse(&origin),
        parent_session_id: row.get("parent_session_id")?,
        effort: row.get("effort")?,
        requested_permission_mode,
        permission_mode: Some(
            requested_permission_mode.unwrap_or(pipeline::policy_for(stage).permission_mode),
        ),
        // A Lead is a user's session; `origin = 'lead'` parses as `User` on an older server too.
        lead: origin == LEAD_ORIGIN,
        agent_key,
        agent_name: row.get("agent_name")?,
        agent_exists: None,
        permission_mode_origin,
        agent_helpers,
        allow_network: row.get::<_, i64>("allow_network").unwrap_or(0) != 0,
    })
}

const PREVIEW_CHARS: usize = 120;

/// Correlated subquery over `sessions`: its first `userMessage` payload.
const FIRST_PROMPT: &str = "(SELECT payload FROM session_events e
                             WHERE e.session_id = sessions.id AND e.kind = 'userMessage'
                             ORDER BY e.seq LIMIT 1) AS first_prompt";

/// The user's own first text: `first_input`, else recovered from the first
/// turn for rows that predate it.
fn user_input(row: &Row<'_>) -> rusqlite::Result<Option<String>> {
    if let Some(input) = row.get::<_, Option<String>>("first_input")? {
        return Ok(Some(input));
    }
    // Strict: `Stage::parse` reads a newer server's stage as General.
    let Some(stage) = Stage::try_parse(&row.get::<_, String>("stage")?) else {
        return Ok(None);
    };
    let payload: Option<String> = row.get("first_prompt")?;
    Ok(payload.as_deref().and_then(|payload| {
        let SessionEvent::UserMessage { text, .. } = decode_raw_event(payload).ok()? else {
            return None;
        };
        pipeline::recover_input(stage, &text)
    }))
}

/// Flattens text to one line, capped at `PREVIEW_CHARS`.
fn preview_of(text: &str) -> Option<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cut: String = flat.chars().take(PREVIEW_CHARS).collect();
    if cut.len() < flat.len() {
        cut.push('…');
    }
    (!cut.is_empty()).then_some(cut)
}

fn new_row(new: &NewSession) -> Session {
    Session {
        id: new.id.clone(),
        workstream_id: new.workstream_id.clone(),
        stage: new.stage,
        harness: new.harness,
        provider_session_id: None,
        cwd: new.cwd.clone(),
        state: SessionState::Starting,
        model: None,
        cost_usd: None,
        started_at: now_ms(),
        ended_at: None,
        exit_summary: None,
        title: None,
        preview: None,
        archived_at: None,
        working: true,
        last_active_at: None,
        goal: None,
        origin: SessionOrigin::User,
        parent_session_id: None,
        effort: None,
        requested_permission_mode: None,
        permission_mode: Some(pipeline::policy_for(new.stage).permission_mode),
        lead: false,
        agent_key: None,
        agent_name: None,
        agent_exists: None,
        permission_mode_origin: None,
        agent_helpers: None,
        allow_network: false,
    }
}

fn insert_row(
    conn: &rusqlite::Connection,
    session: &Session,
    first_input: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO sessions (id, workstream_id, stage, harness, claude_session_id, cwd,
                                       state, model, cost_usd, started_at, ended_at, exit_summary,
                                       first_input)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            session.id,
            session.workstream_id,
            session.stage.as_str(),
            session.harness.as_str(),
            session.provider_session_id,
            session.cwd,
            session.state.as_str(),
            session.model,
            session.cost_usd,
            session.started_at,
            session.ended_at,
            session.exit_summary,
            first_input,
        ],
    )?;
    Ok(())
}

pub struct Mention {
    pub seq: i64,
    pub payload: String,
    pub created_at: f64,
}

impl Db {
    /// Leads and agent chats that are archived, or that ended with no conversation to resume.
    pub fn finished_lead_session_ids(&self) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut statement = conn.prepare(
                "SELECT id FROM sessions
                 WHERE (origin = 'lead' OR agent_key IS NOT NULL)
                   AND (archived_at IS NOT NULL
                        OR (ended_at IS NOT NULL AND claude_session_id IS NULL))",
            )?;

            statement.query_map([], |row| row.get(0))?.collect()
        })
    }

    pub fn session_exists(&self, id: &str) -> Result<bool> {
        self.with(|conn| {
            conn.query_row("SELECT 1 FROM sessions WHERE id = ?1", params![id], |_| {
                Ok(true)
            })
            .optional()
            .map(|row| row.unwrap_or(false))
        })
    }

    pub fn insert_session(&self, new: NewSession) -> Result<Session> {
        let session = new_row(&new);
        self.with(|conn| insert_row(conn, &session, new.first_input.as_deref()))?;
        Ok(session)
    }

    /// Inserts a session with what its start asked for, and for a Lead that takes over, the
    /// handoff: a crash leaves all of it or none.
    pub fn insert_started_session(
        &self,
        new: NewSession,
        start: SessionStart<'_>,
    ) -> Result<(Session, Option<LeadHandoff>)> {
        let first_turn = serde_json::to_string(start.first_turn)
            .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
        let mut session = new_row(&new);
        let handoff = self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            insert_row(&tx, &session, new.first_input.as_deref())?;
            let origin = match start.lead {
                true => LEAD_ORIGIN,
                false => start.origin.as_str(),
            };
            tx.execute(
                "UPDATE sessions SET model = ?2, effort = ?3, requested_permission_mode = ?4,
                        first_turn = ?5, origin = ?6, parent_session_id = ?7,
                        permission_mode_origin = ?8, agent_key = ?9, agent_name = ?10,
                        agent_snapshot = ?11, allow_network = ?12
                  WHERE id = ?1",
                params![
                    session.id,
                    start.model,
                    start.effort,
                    start.permission_mode.map(PermissionMode::as_str),
                    first_turn,
                    origin,
                    start.parent_session_id,
                    start
                        .permission_mode_origin
                        .map(PermissionModeOrigin::as_str),
                    start.agent_key,
                    start.agent_name,
                    start.agent_snapshot,
                    i64::from(start.allow_network),
                ],
            )?;
            let handoff = start
                .takes_over
                .filter(|_| start.lead)
                .map(|from| lead_handoffs::take_over(&tx, from, &session.id))
                .transpose()?;
            tx.commit()?;
            Ok(handoff)
        })?;
        session.model = start.model.map(str::to_string);
        session.effort = start.effort.map(str::to_string);
        session.requested_permission_mode = start.permission_mode;
        session.permission_mode = start.permission_mode.or(session.permission_mode);
        session.permission_mode_origin = start.permission_mode_origin;
        session.agent_key = start.agent_key.map(str::to_string);
        session.agent_name = start.agent_name.map(str::to_string);
        session.agent_exists = start.agent_key.map(|_| true);
        session.agent_helpers = start
            .agent_snapshot
            .and_then(|raw| serde_json::from_str::<ChatAgentSnapshot>(raw).ok())
            .map(|snap| snap.session_helpers());
        session.allow_network = start.allow_network;
        session.origin = start.origin;
        session.parent_session_id = start.parent_session_id.map(str::to_string);
        session.lead = start.lead;
        Ok((session, handoff))
    }

    pub fn get_session(&self, id: &str) -> Result<Option<Session>> {
        self.with(|conn| {
            conn.query_row(
                &format!("SELECT {COLS} FROM sessions WHERE id = ?1"),
                params![id],
                row_to_session,
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
    }

    /// A session with no recoverable user text keeps a `None` preview and the
    /// caller falls back to the stage label.
    pub fn list_sessions(&self, workstream_id: &str) -> Result<Vec<Session>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {COLS}, first_input, {FIRST_PROMPT}
                   FROM sessions WHERE workstream_id = ?1 ORDER BY started_at"
            ))?;
            let rows = stmt.query_map(params![workstream_id], |row| {
                let mut session = row_to_session(row)?;
                session.preview = user_input(row)?.as_deref().and_then(preview_of);
                Ok(session)
            })?;
            rows.collect()
        })
    }

    pub fn lead_links(&self, project_path: &str) -> Result<Vec<LeadLink>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.id, s.workstream_id, s.origin, s.parent_session_id, s.started_at, s.harness
                   FROM sessions s JOIN workstreams w ON w.id = s.workstream_id
                  WHERE w.project_path = ?1 AND w.status = 'active' AND s.archived_at IS NULL",
            )?;
            let rows = stmt.query_map(params![project_path], |row| {
                let origin: String = row.get("origin")?;
                let parent: Option<String> = row.get("parent_session_id")?;
                Ok(LeadLink {
                    id: row.get("id")?,
                    harness: Harness::parse(&row.get::<_, String>("harness")?),
                    workstream_id: row.get("workstream_id")?,
                    lead: origin == LEAD_ORIGIN,
                    spawn_parent: parent
                        .filter(|_| SessionOrigin::parse(&origin) == SessionOrigin::Agent),
                    started_at: row.get("started_at")?,
                })
            })?;
            rows.collect()
        })
    }

    /// `None` once the session is titled or has no user text to title it from.
    pub fn session_title_source(&self, id: &str) -> Result<Option<SessionTitleSource>> {
        self.with(|conn| {
            conn.query_row(
                &format!(
                    "SELECT workstream_id, stage, first_input, {FIRST_PROMPT}
                       FROM sessions WHERE id = ?1 AND title IS NULL"
                ),
                params![id],
                |row| {
                    let Some(input) = user_input(row)? else {
                        return Ok(None);
                    };
                    Ok(Some(SessionTitleSource {
                        workstream_id: row.get("workstream_id")?,
                        input,
                    }))
                },
            )
            .optional()
            .map(Option::flatten)
        })
    }

    pub fn set_session_state(&self, id: &str, state: SessionState) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET state = ?2 WHERE id = ?1",
                params![id, state.as_str()],
            )?;
            Ok(())
        })
    }

    pub fn set_session_model(&self, id: &str, model: Option<&str>) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET model = ?2 WHERE id = ?1",
                params![id, model],
            )?;
            Ok(())
        })
    }

    /// The model and effort belong to the old harness, so they go with it.
    pub fn set_session_harness(
        &self,
        id: &str,
        harness: Harness,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET harness = ?2, model = ?3, effort = ?4 WHERE id = ?1",
                params![id, harness.as_str(), model, effort],
            )?;
            Ok(())
        })
    }

    pub fn set_session_requested_permission_mode(
        &self,
        id: &str,
        mode: Option<PermissionMode>,
        origin: Option<PermissionModeOrigin>,
    ) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions
                 SET requested_permission_mode = ?2,
                     permission_mode_origin = CASE WHEN agent_key IS NOT NULL THEN ?3 ELSE NULL END
                 WHERE id = ?1",
                params![
                    id,
                    mode.map(PermissionMode::as_str),
                    origin.map(PermissionModeOrigin::as_str),
                ],
            )?;
            Ok(())
        })
    }

    pub fn require_session_agent_snapshot(
        &self,
        id: &str,
        agent_name: &str,
    ) -> Result<ChatAgentSnapshot> {
        let row: Option<(Option<String>, i64)> = self.with(|conn| {
            conn.query_row(
                "SELECT agent_snapshot, allow_network FROM sessions WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })?;
        let Some((Some(raw), allow_network)) =
            row.filter(|(raw, _)| raw.as_deref().is_some_and(|s| !s.trim().is_empty()))
        else {
            return Err(CoreError::ChatAgentMalformed {
                name: agent_name.to_string(),
                detail: "The saved settings for this agent chat are missing.".into(),
            });
        };
        let mut snap: ChatAgentSnapshot =
            serde_json::from_str(&raw).map_err(|e| CoreError::ChatAgentMalformed {
                name: agent_name.to_string(),
                detail: format!("The saved settings for this agent chat could not be read: {e}"),
            })?;
        if !snap.validate() {
            return Err(CoreError::ChatAgentMalformed {
                name: agent_name.to_string(),
                detail: "The saved settings for this agent chat are incomplete.".into(),
            });
        }
        snap.allow_network = allow_network != 0 || snap.allow_network;
        Ok(snap)
    }

    pub fn session_agent_protections(
        &self,
        id: &str,
    ) -> Result<crate::agent_protections::ProtectionPolicy> {
        struct ProtectionRow {
            agent_key: Option<String>,
            agent_name: Option<String>,
            snapshot: Option<String>,
            allow_network: i64,
        }
        let row = self.with(|conn| {
            conn.query_row(
                "SELECT agent_key, agent_name, agent_snapshot, allow_network FROM sessions WHERE id = ?1",
                params![id],
                |row| {
                    Ok(ProtectionRow {
                        agent_key: row.get(0)?,
                        agent_name: row.get(1)?,
                        snapshot: row.get(2)?,
                        allow_network: row.get(3)?,
                    })
                },
            )
            .optional()
        })?;
        let Some(ProtectionRow {
            agent_key,
            agent_name,
            snapshot,
            allow_network,
        }) = row
        else {
            return Err(CoreError::SessionNotFound {
                session_id: id.to_string(),
            });
        };
        if agent_key.is_none() && snapshot.is_none() {
            return Ok(Default::default());
        }
        let name = agent_name
            .or(agent_key)
            .unwrap_or_else(|| "agent".to_string());
        let Some(raw) = snapshot else {
            return Err(CoreError::ChatAgentMalformed {
                name,
                detail: "The saved protections for this agent chat are missing.".into(),
            });
        };
        let mut snap: ChatAgentSnapshot =
            serde_json::from_str(&raw).map_err(|e| CoreError::ChatAgentMalformed {
                name: name.clone(),
                detail: format!("The saved protections for this agent chat could not be read: {e}"),
            })?;
        if !snap.validate() {
            return Err(CoreError::ChatAgentMalformed {
                name,
                detail: "The saved protections for this agent chat are incomplete.".into(),
            });
        }
        snap.allow_network = allow_network != 0 || snap.allow_network;
        Ok(snap.protection_policy())
    }

    pub fn set_session_agent_snapshot(&self, id: &str, snapshot_json: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET agent_snapshot = ?2 WHERE id = ?1",
                params![id, snapshot_json],
            )?;
            Ok(())
        })
    }

    /// A mode the harness reports switching to. `false`, and nothing written, when the session
    /// asks for Auto and the report is only Auto's resolution, the stage's own mode.
    pub fn record_reported_permission_mode(&self, id: &str, mode: PermissionMode) -> Result<bool> {
        self.with(|conn| {
            let row: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT stage, requested_permission_mode FROM sessions WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((stage, requested)) = row else {
                return Ok(true);
            };
            let parsed_requested = requested.as_deref().and_then(PermissionMode::try_parse);
            if parsed_requested.is_none()
                && mode == pipeline::policy_for(Stage::parse(&stage)).permission_mode
            {
                return Ok(false);
            }
            if parsed_requested == Some(mode) {
                return Ok(true);
            }
            conn.execute(
                "UPDATE sessions
                 SET requested_permission_mode = ?2,
                     permission_mode_origin = CASE WHEN agent_key IS NOT NULL THEN ?3 ELSE NULL END
                 WHERE id = ?1",
                params![id, mode.as_str(), PermissionModeOrigin::Person.as_str()],
            )?;
            Ok(true)
        })
    }

    pub fn session_first_input(&self, id: &str) -> Result<Option<String>> {
        self.with(|conn| {
            conn.query_row(
                "SELECT first_input FROM sessions WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
        })
    }

    pub fn session_effort(&self, id: &str) -> Result<Option<String>> {
        self.with(|conn| {
            conn.query_row(
                "SELECT effort FROM sessions WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
    }

    pub fn set_session_effort(&self, id: &str, effort: Option<&str>) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET effort = ?2 WHERE id = ?1",
                params![id, effort],
            )?;
            Ok(())
        })
    }

    /// The hash of the instructions the harness's own conversation last took in, for one that
    /// keeps them across a resume.
    pub fn session_instructions_hash(&self, id: &str) -> Result<Option<String>> {
        self.with(|conn| {
            conn.query_row(
                "SELECT instructions_hash FROM sessions WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
        })
    }

    pub fn set_session_instructions_hash(&self, id: &str, hash: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET instructions_hash = ?2 WHERE id = ?1",
                params![id, hash],
            )?;
            Ok(())
        })
    }

    pub fn set_session_lineage(
        &self,
        id: &str,
        origin: SessionOrigin,
        parent_session_id: Option<&str>,
    ) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET origin = ?2, parent_session_id = ?3 WHERE id = ?1",
                params![id, origin.as_str(), parent_session_id],
            )?;
            Ok(())
        })
    }

    pub fn mark_session_lead(&self, id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET origin = ?2 WHERE id = ?1",
                params![id, LEAD_ORIGIN],
            )?;
            Ok(())
        })
    }

    pub fn set_session_title(&self, id: &str, title: Option<&str>) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET title = ?2 WHERE id = ?1",
                params![id, title],
            )?;
            Ok(())
        })
    }

    /// Never overwrites a title, so a rename that lands first wins.
    pub fn set_session_title_if_unset(&self, id: &str, title: &str) -> Result<bool> {
        self.with(|conn| {
            let changed = conn.execute(
                "UPDATE sessions SET title = ?2 WHERE id = ?1 AND title IS NULL",
                params![id, title],
            )?;
            Ok(changed > 0)
        })
    }

    /// A person's kill; agent revives respect it until the session launches again.
    pub fn set_session_person_stopped(&self, id: &str, stopped: bool) -> Result<()> {
        self.with(|conn| {
            if !stopped {
                // WHY: this mark also says a Lead was replaced, so a relaunch alone would seat it again.
                return conn
                    .execute(
                        "UPDATE sessions SET person_stopped_at = NULL
                          WHERE id = ?1 AND NOT EXISTS(
                                SELECT 1 FROM lead_handoffs WHERE from_session = ?1 AND reverted = 0)",
                        params![id],
                    )
                    .map(drop);
            }
            // WHY: a crash between the mark and the rows would have a later resume give them again.
            let tx = conn.unchecked_transaction()?;
            mark_person_stopped(&tx, id)?;
            drop_persons_held(&tx, id)?;
            drop_shown_held(&tx, id)?;
            tx.commit()
        })
    }

    // WHY: a replaced Lead keeps its held rows until a launch, as a switch taken back seats it again.
    pub fn retire_lead(&self, id: &str) -> Result<()> {
        self.with(|conn| mark_person_stopped(conn, id).map(drop))
    }

    pub fn session_person_stopped(&self, id: &str) -> Result<bool> {
        self.with(|conn| person_stopped(conn, id))
    }

    pub fn set_session_archived(&self, id: &str, archived: bool) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET lead_waits = 0,
                        archived_at = CASE WHEN ?2 THEN COALESCE(archived_at, ?3) END
                  WHERE id = ?1",
                params![id, archived, now_ms()],
            )?;
            Ok(())
        })?;
        self.bump_session_events_rev();
        Ok(())
    }

    // WHY: an archived Lead that came back to the list would sit in place of the one that leads.
    pub fn relist_session(&self, id: &str) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let stays = another_lead_sits(&tx, id)?;
            tx.execute(
                "UPDATE sessions SET archived_at = NULL WHERE id = ?1 AND NOT (origin = 'lead' AND ?2)",
                params![id, stays],
            )?;
            tx.commit()
        })?;
        self.bump_session_events_rev();
        Ok(())
    }

    pub fn delete_session(&self, id: &str) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "DELETE FROM session_events WHERE session_id = ?1",
                params![id],
            )?;
            tx.execute(
                "DELETE FROM held_messages WHERE session_id = ?1",
                params![id],
            )?;
            tx.execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
            tx.commit()
        })?;
        self.bump_session_events_rev();
        Ok(())
    }

    /// A row whose harness the app detached for good: idle like a settled one, with an end time.
    pub fn settle_session(&self, id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET state = ?2, ended_at = ?3 WHERE id = ?1",
                params![id, SessionState::Idle.as_str(), now_ms()],
            )?;
            Ok(())
        })
    }

    /// Rows a previous server left live; their harnesses died with it. Queues a wake for each mid-turn one and counts them.
    pub fn settle_stale_sessions(&self) -> Result<usize> {
        let stale = [
            SessionState::Starting.as_str(),
            SessionState::Running.as_str(),
            SessionState::AwaitingPermission.as_str(),
            SessionState::AwaitingQuestion.as_str(),
        ];
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let mid_turn = tx
                .prepare(&format!(
                    "SELECT {COLS} FROM sessions WHERE state IN (?1, ?2, ?3, ?4)"
                ))?
                .query_map(stale, row_to_session)?
                .filter_map(|row| row.map(|s| s.working.then_some(s.id)).transpose())
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in &mid_turn {
                tx.execute(
                    "INSERT INTO pending_wakes (session_id, mid_turn) VALUES (?1, 1)
                     ON CONFLICT(session_id) DO UPDATE SET mid_turn = 1",
                    params![id],
                )?;
            }
            tx.execute(
                "UPDATE sessions SET state = ?1 WHERE state IN (?2, ?3, ?4, ?5)",
                params![
                    SessionState::Idle.as_str(),
                    stale[0],
                    stale[1],
                    stale[2],
                    stale[3]
                ],
            )?;
            tx.commit()?;
            Ok(mid_turn.len())
        })
    }

    /// A start the previous run never launched ends failed, keeping its first turn, as a failed launch does.
    pub fn fail_unlaunched_sessions(&self, reason: &str) -> Result<usize> {
        let unlaunched: Vec<UnlaunchedRow> = self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, stage, origin, first_turn, first_input, kinds IS NOT NULL
                   FROM (SELECT s.*, (SELECT group_concat(e.kind) FROM session_events e
                                       WHERE e.session_id = s.id) AS kinds
                           FROM sessions s WHERE s.state = ?1)
                  WHERE kinds IS NULL OR (kinds = 'userMessage' AND origin NOT IN (?2, ?3))",
            )?;
            let rows = stmt.query_map(
                params![
                    SessionState::Starting.as_str(),
                    SessionOrigin::Goal.as_str(),
                    SessionOrigin::Agent.as_str(),
                ],
                |row| {
                    Ok(UnlaunchedRow {
                        id: row.get(0)?,
                        stage: row.get(1)?,
                        origin: SessionOrigin::parse(&row.get::<_, String>(2)?),
                        first_turn: row.get(3)?,
                        first_input: row.get(4)?,
                        prompt_stored: row.get(5)?,
                    })
                },
            )?;
            rows.collect()
        })?;
        for row in &unlaunched {
            // A goal's or an agent's start is discarded when it fails, as `start_detached` and goals do.
            if row.origin != SessionOrigin::User {
                self.delete_session(&row.id)?;
                continue;
            }
            if row.prompt_stored {
                self.append_failed_start(&row.id, None, reason)?;
                continue;
            }
            // Rows from before `first_turn` existed keep only the raw input.
            let turn = row
                .first_turn
                .as_deref()
                .and_then(|json| serde_json::from_str::<FirstTurnRecord>(json).ok())
                .or_else(|| {
                    row.first_input.clone().map(|text| FirstTurnRecord {
                        text,
                        prompt_name: None,
                        client_message_id: uuid::Uuid::new_v4().to_string(),
                        attachments: Vec::new(),
                    })
                });
            let prompt = turn.map(|turn| SessionEvent::UserMessage {
                text: turn.text,
                stage: Some(row.stage.clone()),
                prompt_name: turn.prompt_name,
                client_message_id: Some(turn.client_message_id),
                author: None,
                attachments: turn.attachments,
            });
            self.append_failed_start(&row.id, prompt, reason)?;
        }
        Ok(unlaunched.len())
    }

    /// The prompt and a `spawn_failed` exit after the session's last row, with the row ended to match.
    pub fn append_failed_start(
        &self,
        id: &str,
        prompt: Option<SessionEvent>,
        reason: &str,
    ) -> Result<()> {
        let exit = SessionEvent::Exited {
            outcome: ExitOutcome::SpawnFailed,
            code: None,
            stderr_tail: reason.to_string(),
        };
        let failed = SessionRowMutation {
            state: FieldOp::Set(SessionState::SpawnFailed),
            ended_at: FieldOp::Set(now_ms()),
            exit_summary: FieldOp::Set(reason.to_string()),
            ..Default::default()
        };
        let rows = prompt
            .into_iter()
            .map(|e| (e, SessionRowMutation::default()))
            .chain([(exit, failed)]);
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let first = next_seq(&tx, id)?;
            for (offset, (event, mutation)) in rows.enumerate() {
                let payload = encode_raw_event(&event)?;
                apply_event(
                    &tx,
                    id,
                    first + offset as i64,
                    event.kind(),
                    &payload,
                    mutation,
                    now_ms(),
                )?;
            }
            Ok(tx.commit()?)
        })?;
        self.bump_session_events_rev();
        Ok(())
    }

    pub fn set_session_first_turn(&self, id: &str, turn: &FirstTurnRecord) -> Result<()> {
        let json =
            serde_json::to_string(turn).map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET first_turn = ?2 WHERE id = ?1",
                params![id, json],
            )?;
            Ok(())
        })
    }

    pub fn session_first_turn(&self, id: &str) -> Result<Option<FirstTurnRecord>> {
        let json: Option<String> = self.with(|conn| {
            conn.query_row(
                "SELECT first_turn FROM sessions WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
        })?;
        Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
    }

    pub fn append_session_event(
        &self,
        session_id: &str,
        seq: i64,
        kind: &str,
        payload: &str,
    ) -> Result<()> {
        self.with(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO session_events (session_id, seq, kind, payload, created_at)
                 VALUES (?1,?2,?3,?4,?5)",
            )?;
            stmt.execute(params![session_id, seq, kind, payload, now_ms()])?;
            Ok(())
        })?;
        self.bump_session_events_rev();
        Ok(())
    }

    pub fn session_log(&self, session_id: &str) -> Result<Vec<SessionLogEntry>> {
        Ok(decode_session_log(
            session_id,
            self.session_events(session_id)?,
        ))
    }

    pub(crate) fn session_log_after(
        &self,
        session_id: &str,
        after_seq: Option<i64>,
    ) -> Result<Vec<SessionLogEntry>> {
        let rows = self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT seq, kind, payload, created_at FROM session_events
                 WHERE session_id = ?1 AND seq > ?2 ORDER BY seq",
            )?;
            let rows = stmt.query_map(params![session_id, after_seq.unwrap_or(-1)], |row| {
                Ok(StoredEvent {
                    seq: row.get::<_, i64>("seq")? as f64,
                    kind: row.get("kind")?,
                    payload: row.get("payload")?,
                    created_at: row.get("created_at")?,
                })
            })?;
            rows.collect()
        })?;
        Ok(decode_session_log(session_id, rows))
    }

    pub(crate) fn session_event_created_at(
        &self,
        session_id: &str,
        seq: i64,
    ) -> Result<Option<f64>> {
        self.with(|conn| {
            conn.query_row(
                "SELECT created_at FROM session_events WHERE session_id = ?1 AND seq = ?2",
                params![session_id, seq],
                |row| row.get(0),
            )
            .optional()
        })
    }

    pub fn next_session_seq(&self, session_id: &str) -> Result<i64> {
        self.with(|conn| next_seq(conn, session_id))
    }

    /// `(rev, reset_rev)`, or `(0, 0)` when the session has no row.
    pub(crate) fn session_rev(&self, session_id: &str) -> Result<(u64, u64)> {
        self.with(|conn| {
            let row = conn
                .query_row(
                    "SELECT rev, reset_rev FROM sessions WHERE id = ?1",
                    params![session_id],
                    |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, i64>(1)? as u64)),
                )
                .optional()?;
            Ok(row.unwrap_or((0, 0)))
        })
    }

    pub(crate) fn session_actor_state(&self, session_id: &str) -> Result<Option<String>> {
        self.with(|conn| {
            let state = conn
                .query_row(
                    "SELECT actor_state FROM sessions WHERE id = ?1",
                    params![session_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?;
            Ok(state.flatten())
        })
    }

    pub(crate) fn set_session_actor_state(&self, session_id: &str, state: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE sessions SET actor_state = ?2 WHERE id = ?1",
                params![session_id, state],
            )?;
            Ok(())
        })
    }

    /// `(rev, reset_rev, working)` for a session with no running actor; `None` without a row.
    pub(crate) fn session_rev_state(&self, session_id: &str) -> Result<Option<(u64, u64, bool)>> {
        self.with(|conn| {
            conn.query_row(
                &format!("SELECT rev, reset_rev, {COLS} FROM sessions WHERE id = ?1"),
                params![session_id],
                |row| {
                    let state = SessionState::parse(&row.get::<_, String>("state")?);
                    let last_turn_kind: Option<String> = row.get("last_turn_kind")?;
                    Ok((
                        row.get::<_, i64>("rev")? as u64,
                        row.get::<_, i64>("reset_rev")? as u64,
                        is_working(state, last_turn_kind.as_deref()),
                    ))
                },
            )
            .optional()
        })
    }

    /// Bumps `rev` and sets `reset_rev` to match, for a rewind boundary that
    /// failed to persist or a restore. Both right-hand `rev`s read the old value.
    pub(crate) fn bump_session_reset(&self, session_id: &str) -> Result<u64> {
        self.with(|conn| bump_reset(conn, session_id))
    }

    /// A page of raw rows in seq order, decoded as `session_log_after` does; a backward page
    /// holds the newest rows before its seq. It stops before the row that would pass
    /// `max_bytes` of payload, but always holds one.
    pub(crate) fn session_log_page(
        &self,
        session_id: &str,
        from: PageFrom,
        limit: u32,
        max_bytes: usize,
    ) -> Result<SessionLogPage> {
        let (sql, bound) = match from {
            PageFrom::After(seq) => (
                "SELECT seq, kind, payload, created_at FROM session_events
                 WHERE session_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
                seq.unwrap_or(-1),
            ),
            PageFrom::Before(seq) => (
                "SELECT seq, kind, payload, created_at FROM session_events
                 WHERE session_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3",
                seq.unwrap_or(i64::MAX),
            ),
        };
        let mut rows: Vec<StoredEvent> = self.with(|conn| {
            let mut stmt = conn.prepare(sql)?;
            let mut rows = stmt.query(params![session_id, bound, limit])?;
            let mut page = Vec::new();
            let mut bytes = 0;
            while let Some(row) = rows.next()? {
                let size = match row.get_ref("payload")? {
                    ValueRef::Text(payload) | ValueRef::Blob(payload) => payload.len(),
                    _ => 0,
                };
                if !page.is_empty() && bytes + size > max_bytes {
                    break;
                }
                bytes += size;
                page.push(StoredEvent {
                    seq: row.get::<_, i64>("seq")? as f64,
                    kind: row.get("kind")?,
                    payload: row.get("payload")?,
                    created_at: row.get("created_at")?,
                });
            }
            Ok(page)
        })?;
        if let PageFrom::Before(_) = from {
            rows.reverse();
        }

        let last = rows.last().map(|r| (r.seq as i64, r.created_at));
        let after_last = match (last, from) {
            (Some((seq, _)), _) => seq,
            (None, PageFrom::After(seq)) => seq.unwrap_or(-1),
            (None, PageFrom::Before(seq)) => seq.map_or(-1, |seq| seq - 1),
        };
        let first = rows.first().map(|r| (r.seq as i64, r.created_at));
        let (remaining, earlier) = self.with(|conn| {
            let remaining = conn.query_row(
                "SELECT COUNT(*) FROM session_events WHERE session_id = ?1 AND seq > ?2",
                params![session_id, after_last],
                |row| row.get::<_, i64>(0),
            )?;
            let earlier = match (from, first) {
                (PageFrom::Before(_), Some((seq, created_at))) => conn
                    .query_row(
                        "SELECT 1 FROM session_events WHERE session_id = ?1 AND seq < ?2 LIMIT 1",
                        params![session_id, seq],
                        |_| Ok((seq, created_at)),
                    )
                    .optional()?,
                _ => None,
            };
            Ok((remaining, earlier))
        })?;

        Ok(SessionLogPage {
            entries: decode_session_log(session_id, rows),
            last,
            earlier,
            remaining: remaining as u32,
        })
    }

    /// The ask rows naming one of `request_ids`, oldest first, with their payload bytes.
    pub(crate) fn session_open_asks(
        &self,
        session_id: &str,
        request_ids: &[String],
    ) -> Result<(Vec<SessionLogEntry>, usize)> {
        if request_ids.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let rows: Vec<StoredEvent> = self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT seq, kind, payload, created_at FROM session_events
                 WHERE session_id = ?1 AND kind IN ('permissionAsk', 'questionAsk') ORDER BY seq",
            )?;
            let rows = stmt.query_map(params![session_id], |row| {
                Ok(StoredEvent {
                    seq: row.get::<_, i64>("seq")? as f64,
                    kind: row.get("kind")?,
                    payload: row.get("payload")?,
                    created_at: row.get("created_at")?,
                })
            })?;
            rows.collect()
        })?;
        let asks: Vec<SessionLogEntry> = decode_session_log(session_id, rows)
            .into_iter()
            .filter(|entry| match &entry.event {
                SessionEvent::PermissionAsk { request_id, .. }
                | SessionEvent::QuestionAsk { request_id, .. } => request_ids.contains(request_id),
                _ => false,
            })
            .collect();
        let bytes = asks
            .iter()
            .map(|ask| encode_raw_event(&ask.event).map_or(0, |payload| payload.len()))
            .sum();
        Ok((asks, bytes))
    }

    pub fn session_events(&self, session_id: &str) -> Result<Vec<StoredEvent>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT seq, kind, payload, created_at FROM session_events
                 WHERE session_id = ?1 ORDER BY seq",
            )?;
            let rows = stmt.query_map(params![session_id], |row| {
                Ok(StoredEvent {
                    seq: row.get::<_, i64>("seq")? as f64,
                    kind: row.get("kind")?,
                    payload: row.get("payload")?,
                    created_at: row.get("created_at")?,
                })
            })?;
            rows.collect()
        })
    }

    pub fn session_log_mentions(
        &self,
        session_id: &str,
        needle: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<Mention>> {
        self.with(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT seq, payload, created_at FROM session_events
                 WHERE session_id = ?1 AND seq > ?2 AND instr(payload, ?3) > 0
                 ORDER BY seq
                 LIMIT ?4",
            )?;
            stmt.query_map(
                params![session_id, after_seq, needle, limit as i64],
                |row| {
                    Ok(Mention {
                        seq: row.get(0)?,
                        payload: row.get(1)?,
                        created_at: row.get(2)?,
                    })
                },
            )?
            .collect()
        })
    }

    pub fn harness_sessions(&self, session_id: &str) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT json_extract(payload, '$.claudeSessionId') AS id FROM session_events
                 WHERE session_id = ?1 AND kind = 'init' AND id IS NOT NULL
                 GROUP BY id ORDER BY MAX(seq) DESC",
            )?;
            stmt.query_map(params![session_id], |row| row.get(0))?
                .collect()
        })
    }

    pub fn nth_user_message_seq(&self, session_id: &str, n: usize) -> Result<Option<i64>> {
        if n == 0 {
            return Ok(None);
        }
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT seq FROM session_events
                 WHERE session_id = ?1 AND kind = 'userMessage'
                 ORDER BY seq
                 LIMIT 1 OFFSET ?2",
            )?;
            let mut rows = stmt.query(params![session_id, (n - 1) as i64])?;
            if let Some(row) = rows.next()? {
                Ok(Some(row.get(0)?))
            } else {
                Ok(None)
            }
        })
    }

    pub fn shows_message(&self, session_id: &str, client_message_id: &str) -> Result<bool> {
        self.with(|conn| shows_message(conn, session_id, client_message_id))
    }

    pub fn declines_message(&self, session_id: &str, client_message_id: &str) -> Result<bool> {
        self.with(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM session_events
                                WHERE session_id = ?1 AND kind = 'commandLifecycle'
                                  AND json_extract(payload, '$.state') IN ('cancelled', 'withdrawn')
                                  AND json_extract(payload, '$.commandUuid') = ?2)
                     OR EXISTS(SELECT 1 FROM session_events, json_each(payload, '$.declined')
                                WHERE session_id = ?1 AND kind = 'rewound' AND value = ?2)",
                params![session_id, client_message_id],
                |row| row.get(0),
            )
        })
    }

    pub fn count_user_messages(&self, session_id: &str) -> Result<usize> {
        self.with(|conn| {
            let n: i64 = conn.query_row(
                "SELECT COUNT(*) FROM session_events
                 WHERE session_id = ?1 AND kind = 'userMessage'",
                params![session_id],
                |row| row.get(0),
            )?;
            Ok(n.max(0) as usize)
        })
    }

    pub fn prior_turns(&self, session_id: &str) -> Result<PriorTurns> {
        let kinds: Vec<String> = self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT kind FROM session_events
                 WHERE session_id = ?1 AND kind IN ('userMessage', 'turnDone', 'exited')
                 ORDER BY seq",
            )?;
            let kinds = stmt.query_map(params![session_id], |row| row.get(0))?;
            kinds.collect::<rusqlite::Result<_>>()
        })?;
        let (prior, _) =
            kinds
                .iter()
                .fold((PriorTurns::default(), false), |(mut prior, open), kind| {
                    if kind != "userMessage" {
                        return (prior, false);
                    }
                    prior.messages += 1;
                    prior.joined.extend(open.then_some(prior.messages));
                    (prior, true)
                });
        Ok(prior)
    }

    pub(crate) fn session_rewinds(&self, session_id: &str) -> Result<Rewinds> {
        let kept = self.prior_turns(session_id)?;
        let marks: Vec<(String, String)> = self.with(|conn| {
            conn.prepare(
                "SELECT kind, payload FROM session_events
                 WHERE session_id = ?1 AND kind IN ('init', 'rewound')
                 ORDER BY seq",
            )?
            .query_map(params![session_id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
        })?;
        Ok(marks.into_iter().fold(
            Rewinds {
                kept,
                ..Rewinds::default()
            },
            |mut rewinds, (kind, payload)| {
                rewinds.owed.clear();
                if kind == "rewound"
                    && let Ok(SessionEvent::Rewound { removed, owed, .. }) =
                        decode_raw_event(&payload)
                {
                    rewinds.any = true;
                    rewinds.removed.extend(removed);
                    rewinds.owed = owed;
                }
                rewinds
            },
        ))
    }

    pub fn session_turn_log(&self, id: &str) -> Result<Vec<SessionLogEntry>> {
        let rows = self.with(|conn| {
            conn.prepare(
                "SELECT seq, kind, payload, created_at FROM session_events
                  WHERE session_id = ?1
                    AND kind IN ('init', 'userMessage', 'assistantText', 'thinking', 'toolUse',
                                 'permissionAsk', 'questionAsk', 'turnDone', 'relaunched',
                                 'rewound', 'exited', 'commandLifecycle')
                  ORDER BY seq",
            )?
            .query_map(params![id], |row| {
                Ok(StoredEvent {
                    seq: row.get::<_, i64>("seq")? as f64,
                    kind: row.get("kind")?,
                    payload: row.get("payload")?,
                    created_at: row.get("created_at")?,
                })
            })?
            .collect()
        })?;
        Ok(decode_session_log(id, rows))
    }

    pub fn record_session_stops(
        &self,
        id: &str,
        stops: &[SessionStop],
        cut: &[String],
        killed: bool,
    ) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            for stop in stops {
                tx.execute(
                    "INSERT INTO session_stops (session_id, seq, client_message_id)
                     VALUES (?1, ?2, ?3)",
                    params![id, stop.seq, stop.client_message_id],
                )?;
            }
            for nonce in cut {
                tx.execute(
                    "DELETE FROM held_messages WHERE session_id = ?1 AND nonce = ?2",
                    params![id, nonce],
                )?;
            }
            if killed {
                drop_persons_held(&tx, id)?;
            }
            tx.commit()
        })
    }

    pub fn session_stops(&self, id: &str) -> Result<Vec<SessionStop>> {
        self.with(|conn| {
            conn.prepare(
                "SELECT seq, client_message_id FROM session_stops
                  WHERE session_id = ?1 ORDER BY seq, rowid",
            )?
            .query_map(params![id], |row| {
                Ok(SessionStop {
                    seq: row.get("seq")?,
                    client_message_id: row.get("client_message_id")?,
                })
            })?
            .collect()
        })
    }

    pub fn session_last_thread_tokens(&self, id: &str) -> Result<u64> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT payload FROM session_events
                  WHERE session_id = ?1 AND kind IN ('turnDone', 'usage')
                  ORDER BY seq DESC",
            )?;
            let mut rows = stmt.query(params![id])?;
            while let Some(row) = rows.next()? {
                let payload: String = row.get(0)?;
                if let Some(tokens) = serde_json::from_str::<serde_json::Value>(&payload)
                    .ok()
                    .and_then(|v| v.get("threadTokens")?.as_u64())
                {
                    return Ok(tokens);
                }
            }
            Ok(0)
        })
    }

    pub(crate) fn ask_rewind(
        &self,
        session_id: &str,
        cutoff: i64,
        waiting: &[String],
    ) -> Result<()> {
        let waiting = serde_json::json!(waiting).to_string();
        self.with(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO asked_rewinds (session_id, cutoff, waiting, asked_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![session_id, cutoff, waiting, now_ms()],
            )
            .map(drop)
        })
    }

    pub(crate) fn drop_asked_rewind(&self, session_id: &str) -> Result<()> {
        self.with(|conn| drop_asked_rewind(conn, session_id))
    }

    // WHY: a server from before this table can have gone on with the chat, whose new turns stay. Only a
    // launch or another rewind writes these rows; a message can be the old harness's, logged late.
    pub(crate) fn asked_rewinds(&self) -> Result<Vec<AskedRewind>> {
        self.with(|conn| {
            conn.prepare(
                "SELECT session_id, cutoff, waiting FROM asked_rewinds WHERE NOT EXISTS (
                   SELECT 1 FROM session_events e
                    WHERE e.session_id = asked_rewinds.session_id
                      AND e.kind IN ('relaunched', 'rewound') AND e.created_at > asked_at)",
            )?
            .query_map([], |row| {
                let waiting: String = row.get("waiting")?;
                Ok(AskedRewind {
                    session_id: row.get("session_id")?,
                    cutoff: row.get("cutoff")?,
                    waiting: serde_json::from_str(&waiting).unwrap_or_default(),
                })
            })?
            .collect()
        })
    }

    pub(crate) fn asked_rewind(&self, session_id: &str) -> Result<Option<AskedRewind>> {
        let asked = self.asked_rewinds()?;
        Ok(asked.into_iter().find(|ask| ask.session_id == session_id))
    }

    pub(crate) fn rewind_session_events(
        &self,
        session_id: &str,
        cutoff: i64,
        taken_back: &[String],
        boundary_of: impl FnOnce(&[StoredEvent]) -> SessionEvent,
        mutation: SessionRowMutation,
    ) -> Result<Rewind> {
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let (removed, stops) = cut_from(&tx, session_id, cutoff)?;
            drop_asked_rewind(&tx, session_id)?;
            let boundary = boundary_of(&removed);
            let applied = apply_event(
                &tx,
                session_id,
                cutoff,
                boundary.kind(),
                &encode_raw_event(&boundary)?,
                mutation,
                now_ms(),
            )?;
            if let SessionEvent::Rewound { removed, .. } = &boundary {
                for nonce in removed {
                    release_held(&tx, session_id, nonce)?;
                }
            }
            for nonce in taken_back {
                tx.execute(
                    "DELETE FROM held_messages
                      WHERE session_id = ?1 AND nonce = ?2 AND from_person = 1",
                    params![session_id, nonce],
                )?;
            }
            tx.commit()?;
            Ok(Rewind {
                removed,
                stops,
                boundary,
                applied,
            })
        })
        .inspect(|_| self.bump_session_events_rev())
    }

    pub(crate) fn undo_rewind(
        &self,
        session_id: &str,
        cutoff: i64,
        events: &[StoredEvent],
        stops: &[SessionStop],
    ) -> Result<u64> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            cut_from(&tx, session_id, cutoff)?;
            for e in events {
                tx.execute(
                    "INSERT INTO session_events (session_id, seq, kind, payload, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![session_id, e.seq as i64, e.kind, e.payload, e.created_at],
                )?;
            }
            for stop in stops {
                tx.execute(
                    "INSERT INTO session_stops (session_id, seq, client_message_id)
                     VALUES (?1, ?2, ?3)",
                    params![session_id, stop.seq, stop.client_message_id],
                )?;
            }
            tx.execute(
                "UPDATE sessions SET state = ?2 WHERE id = ?1",
                params![session_id, SessionState::Idle.as_str()],
            )?;
            let rev = bump_reset(&tx, session_id)?;
            tx.commit()?;
            Ok(rev)
        })
        .inspect(|_| self.bump_session_events_rev())
    }

    pub(crate) fn codex_lead_auth_tails(
        &self,
        is_own_home: impl Fn(&str) -> bool,
    ) -> Result<Vec<(String, SessionAuthTail)>> {
        self.with(|conn| {
            let mut list = conn.prepare_cached(
                "SELECT id FROM sessions
                  WHERE origin = 'lead' AND harness = 'codex' AND archived_at IS NULL",
            )?;
            let ids: Vec<String> = list
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut working_stmt = conn.prepare_cached(
                "SELECT created_at FROM session_events
                  WHERE session_id = ?1
                    AND kind = 'turnDone'
                    AND json_extract(payload, '$.turnStatus') = 'completed'
                  ORDER BY seq DESC
                  LIMIT 1",
            )?;
            let mut tail_stmt = conn.prepare_cached(
                "SELECT seq, kind, created_at FROM session_events
                  WHERE session_id = ?1
                    AND (kind = 'userMessage'
                         OR (kind = 'turnDone' AND json_extract(payload, '$.turnStatus') = 'completed')
                         OR (kind = 'assistantText' AND json_extract(payload, '$.authRequired') = 1))
                  ORDER BY seq DESC
                  LIMIT 1",
            )?;
            let mut boundary_stmt = conn.prepare_cached(
                "SELECT kind, created_at FROM session_events
                  WHERE session_id = ?1
                    AND seq < ?2
                    AND kind IN ('init', 'exited')
                  ORDER BY seq DESC
                  LIMIT 1",
            )?;
            ids.into_iter()
                .filter(|id| is_own_home(id))
                .map(|id| {
                    let latest_working_ms: Option<f64> = working_stmt
                        .query_row(params![&id], |row| row.get(0))
                        .optional()?;
                    let tail: Option<(i64, String, f64)> = tail_stmt
                        .query_row(params![&id], |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                        })
                        .optional()?;
                    let open_rejection = match tail {
                        Some((rej_seq, ref kind, rejected_at)) if kind == "assistantText" => {
                            let boundary: Option<(String, f64)> = boundary_stmt
                                .query_row(params![&id, rej_seq], |row| {
                                    Ok((row.get(0)?, row.get(1)?))
                                })
                                .optional()?;
                            match boundary {
                                Some((ref kind, init_at)) if kind == "init" => {
                                    Some((init_at, rejected_at))
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    Ok((
                        id,
                        SessionAuthTail {
                            latest_working_ms,
                            open_rejection,
                        },
                    ))
                })
                .collect()
        })
    }

    pub fn record_orphan(&self, pid: i64, session_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO orphan_pids (pid, session_id, spawned_at)
                 VALUES (?1,?2,?3)",
                params![pid, session_id, now_ms()],
            )?;
            Ok(())
        })
    }

    pub fn clear_orphans_for(&self, session_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "DELETE FROM orphan_pids WHERE session_id = ?1",
                params![session_id],
            )?;
            Ok(())
        })
    }

    /// Pid, session id and when the pid was recorded, in ms.
    pub fn list_orphans(&self) -> Result<Vec<(i64, String, f64)>> {
        self.with(|conn| {
            let mut stmt = conn.prepare("SELECT pid, session_id, spawned_at FROM orphan_pids")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect()
        })
    }

    pub fn queue_orphan_wakes(&self, running: &HashSet<i64>) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "INSERT OR IGNORE INTO pending_wakes (session_id, mid_turn)
                 SELECT DISTINCT session_id, 0 FROM orphan_pids",
                [],
            )?;
            let pids: Vec<i64> = (tx.prepare("SELECT pid FROM orphan_pids")?)
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for pid in pids.iter().filter(|pid| !running.contains(pid)) {
                tx.execute("DELETE FROM orphan_pids WHERE pid = ?1", [pid])?;
            }
            tx.commit()
        })
    }

    pub fn pending_wakes(&self) -> Result<Vec<(String, bool)>> {
        self.with(|conn| {
            let mut stmt =
                conn.prepare("SELECT session_id, mid_turn FROM pending_wakes ORDER BY session_id")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect()
        })
    }

    pub fn unanswered_restart_wakes(&self, session_id: &str) -> Result<u32> {
        self.with(|conn| {
            conn.query_row(
                &format!("SELECT {UNANSWERED_WAKES} FROM sessions WHERE id = ?1"),
                params![session_id],
                |row| row.get(0),
            )
            .optional()
            .map(Option::unwrap_or_default)
        })
    }

    pub fn record_restart_wake(&self, session_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                &format!(
                    "UPDATE sessions
                        SET restart_wakes = {UNANSWERED_WAKES} + 1,
                            restart_wake_seq = (SELECT COALESCE(MAX(seq), -1) FROM session_events
                                                 WHERE session_id = sessions.id)
                      WHERE id = ?1"
                ),
                params![session_id],
            )?;
            Ok(())
        })
    }

    pub fn delete_pending_wake(&self, session_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "DELETE FROM pending_wakes WHERE session_id = ?1",
                params![session_id],
            )?;
            Ok(())
        })
    }

    pub fn hold_message(&self, held: &HeldMessage) -> Result<()> {
        let sender = held
            .sender
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
        let attachments = (!held.attachments.is_empty())
            .then(|| serde_json::to_string(&held.attachments))
            .transpose()
            .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
        self.with(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO held_messages
                 (session_id, nonce, text, prompt_name, author_id, author_device, sender, project_path, resent, attachments, from_person)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    held.session_id,
                    held.nonce,
                    held.text,
                    held.prompt_name,
                    held.author.as_ref().map(|a| &a.client_id),
                    held.author.as_ref().map(|a| &a.device),
                    sender,
                    held.project_path,
                    held.resent,
                    attachments,
                    held.from_person,
                ],
            )?;
            Ok(())
        })
    }

    /// A message no sender waits on is released wherever it is held: a Lead switch can move it
    /// while the harness that was given it is still reading.
    pub fn release_held(&self, session_id: &str, nonce: &str) -> Result<()> {
        self.with(|conn| release_held(conn, session_id, nonce))
    }

    pub fn knows_message(&self, session_id: &str, id: &str) -> Result<bool> {
        let held = self.with(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM held_messages WHERE session_id = ?1 AND nonce = ?2)",
                params![session_id, id],
                |row| row.get(0),
            )
        })?;
        Ok(held || self.shows_message(session_id, id)? || self.declines_message(session_id, id)?)
    }

    pub fn settle_held(&self, held: &HeldMessage, lead_enabled: bool) -> Result<()> {
        let shown = SessionEvent::UserMessage {
            text: held.text.clone(),
            stage: None,
            prompt_name: held.prompt_name.clone(),
            client_message_id: Some(held.nonce.clone()),
            author: held.author.clone(),
            attachments: held.attachments.clone(),
        };
        let logged = self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let unshown = held.from_person && !shows_message(&tx, &held.session_id, &held.nonce)?;
            if unshown {
                apply_event(
                    &tx,
                    &held.session_id,
                    next_seq(&tx, &held.session_id)?,
                    shown.kind(),
                    &encode_raw_event(&shown)?,
                    SessionRowMutation::default(),
                    now_ms(),
                )?;
            }
            if !held.from_person {
                record_lead_message_read(&tx, &held.nonce, &held.session_id, lead_enabled)?;
            }
            tx.execute(
                "DELETE FROM held_messages WHERE session_id = ?1 AND nonce = ?2",
                params![held.session_id, held.nonce],
            )?;
            tx.commit()?;
            Ok(unshown)
        })?;
        if logged {
            self.bump_session_events_rev();
        }
        Ok(())
    }

    pub fn mark_held_read(
        &self,
        session_id: &str,
        id: &str,
        lead_enabled: bool,
    ) -> Result<Option<(String, String, String)>> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let announced = record_lead_message_read(&tx, id, session_id, lead_enabled)?;
            if shows_message(&tx, session_id, id)? {
                release_held(&tx, session_id, id)?;
            }
            tx.commit()?;
            Ok(announced)
        })
    }

    /// For a resend that never reached the harness, so it does not count as the one resend.
    pub fn unmark_resent(&self, session_id: &str, nonce: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE held_messages SET resent = 0 WHERE session_id = ?1 AND nonce = ?2",
                params![session_id, nonce],
            )?;
            Ok(())
        })
    }

    /// Removes and returns a session's held messages, oldest first; with `told_only`, only those
    /// whose sender can be told.
    pub fn take_held(&self, session_id: &str, told_only: bool) -> Result<Vec<HeldMessage>> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let held: Vec<HeldMessage> = held_rows(&tx, session_id)?
                .into_iter()
                .filter(|held| !told_only || held.sender.is_some())
                .collect();
            tx.execute(
                "DELETE FROM held_messages WHERE session_id = ?1 AND (?2 = 0 OR sender IS NOT NULL)",
                params![session_id, told_only],
            )?;
            tx.commit()?;
            Ok(held)
        })
    }

    /// For a relaunch: the messages to send again, now marked resent, and those already
    /// resent once, now removed.
    pub fn relaunch_held(&self, session_id: &str) -> Result<(Vec<HeldMessage>, Vec<HeldMessage>)> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            if person_stopped(&tx, session_id)? {
                drop_shown_held(&tx, session_id)?;
            }
            let (lost, resend): (Vec<_>, Vec<_>) = held_rows(&tx, session_id)?
                .into_iter()
                .partition(|held| held.resent && !held.from_person);
            tx.execute(
                "DELETE FROM held_messages WHERE session_id = ?1 AND resent = 1 AND from_person = 0",
                params![session_id],
            )?;
            tx.execute(
                "UPDATE held_messages SET resent = 1 WHERE session_id = ?1",
                params![session_id],
            )?;
            tx.commit()?;
            Ok((resend, lost))
        })
    }

    pub fn drop_persons_held(&self, session_id: &str) -> Result<()> {
        self.with(|conn| drop_persons_held(conn, session_id))
    }

    pub fn held_messages(&self, session_id: &str) -> Result<Vec<HeldMessage>> {
        self.with(|conn| held_rows(conn, session_id))
    }

    pub fn held_session_ids(&self) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut stmt = conn.prepare("SELECT DISTINCT session_id FROM held_messages")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect()
        })
    }

    pub(crate) fn apply_session_event(
        &self,
        session_id: &str,
        seq: i64,
        kind: &str,
        raw_payload: &str,
        mutation: SessionRowMutation,
    ) -> Result<ApplySessionEventOutcome> {
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let outcome = apply_event(&tx, session_id, seq, kind, raw_payload, mutation, now_ms())?;
            tx.commit()?;
            Ok(outcome)
        })
        .inspect(|_| self.bump_session_events_rev())
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct SessionAuthTail {
    pub latest_working_ms: Option<f64>,
    pub open_rejection: Option<(f64, f64)>,
}

pub(super) fn next_seq(conn: &Connection, session_id: &str) -> rusqlite::Result<i64> {
    let max: Option<i64> = conn.query_row(
        "SELECT MAX(seq) FROM session_events WHERE session_id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    Ok(max.map_or(0, |max| max + 1))
}

pub(super) fn apply_event(
    tx: &Transaction<'_>,
    session_id: &str,
    seq: i64,
    kind: &str,
    raw_payload: &str,
    mutation: SessionRowMutation,
    created_at: f64,
) -> Result<ApplySessionEventOutcome> {
    let existing: Option<(String, String, f64)> = tx
        .query_row(
            "SELECT kind, payload, created_at FROM session_events
             WHERE session_id = ?1 AND seq = ?2",
            params![session_id, seq],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;

    let outcome = match existing {
        None => {
            tx.execute(
                "INSERT INTO session_events (session_id, seq, kind, payload, created_at)
                 VALUES (?1,?2,?3,?4,?5)",
                params![session_id, seq, kind, raw_payload, created_at],
            )?;
            let rev = if REV_KINDS.contains(&kind) {
                tx.query_row(
                    // WHY: a rewind boundary is also the rev every reader reloads from.
                    "UPDATE sessions SET rev = rev + 1,
                            reset_rev = CASE WHEN ?2 = 'rewound' THEN rev + 1 ELSE reset_rev END
                      WHERE id = ?1 RETURNING rev",
                    params![session_id, kind],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .map(|rev| rev as u64)
            } else {
                None
            };
            ApplySessionEventOutcome::Applied { rev, created_at }
        }
        Some((existing_kind, existing_payload, created_at)) => {
            if existing_kind == kind && existing_payload == raw_payload {
                ApplySessionEventOutcome::AlreadyApplied { created_at }
            } else {
                return Err(CoreError::SessionSequenceConflict {
                    session_id: session_id.to_string(),
                    seq,
                });
            }
        }
    };
    apply_row_mutation(tx, session_id, &mutation)?;
    match &mutation.reads {
        Some(HeldRelease::Any(nonce)) => release_held(tx, session_id, nonce)?,
        Some(HeldRelease::NonLetter(nonce)) => release_non_letter_held(tx, session_id, nonce)?,
        None => {}
    }
    Ok(outcome)
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeldMessage {
    pub session_id: String,
    pub nonce: String,
    pub text: String,
    pub prompt_name: Option<String>,
    pub attachments: Vec<String>,
    pub author: Option<ClientRef>,
    /// The agent to tell if the message is never read; `None` when no one would read it.
    pub sender: Option<AgentCaller>,
    pub project_path: Option<String>,
    pub resent: bool,
    pub from_person: bool,
}

fn bump_reset(conn: &Connection, session_id: &str) -> rusqlite::Result<u64> {
    let rev: Option<i64> = conn
        .query_row(
            "UPDATE sessions SET rev = rev + 1, reset_rev = rev + 1 WHERE id = ?1 RETURNING rev",
            params![session_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(rev.unwrap_or(0) as u64)
}

fn cut_from(
    tx: &Transaction<'_>,
    session_id: &str,
    cutoff: i64,
) -> rusqlite::Result<(Vec<StoredEvent>, Vec<SessionStop>)> {
    let removed = tx
        .prepare(
            "SELECT seq, kind, payload, created_at FROM session_events
              WHERE session_id = ?1 AND seq >= ?2 ORDER BY seq",
        )?
        .query_map(params![session_id, cutoff], |row| {
            Ok(StoredEvent {
                seq: row.get::<_, i64>("seq")? as f64,
                kind: row.get("kind")?,
                payload: row.get("payload")?,
                created_at: row.get("created_at")?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let stops = tx
        .prepare(
            "SELECT seq, client_message_id FROM session_stops
              WHERE session_id = ?1 AND seq >= ?2 ORDER BY seq, rowid",
        )?
        .query_map(params![session_id, cutoff], |row| {
            Ok(SessionStop {
                seq: row.get("seq")?,
                client_message_id: row.get("client_message_id")?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    for table in ["session_events", "session_stops"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE session_id = ?1 AND seq >= ?2"),
            params![session_id, cutoff],
        )?;
    }
    drop_reply_pieces(tx, session_id)?;
    Ok((removed, stops))
}

fn drop_asked_rewind(conn: &Connection, session_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM asked_rewinds WHERE session_id = ?1",
        params![session_id],
    )
    .map(drop)
}

fn shows_message(
    conn: &Connection,
    session_id: &str,
    client_message_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_events
                        WHERE session_id = ?1 AND kind = 'userMessage'
                          AND json_extract(payload, '$.clientMessageId') = ?2)",
        params![session_id, client_message_id],
        |row| row.get(0),
    )
}

fn release_held(conn: &Connection, session_id: &str, nonce: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM held_messages
          WHERE nonce = ?2 AND (session_id = ?1 OR sender IS NULL)",
        params![session_id, nonce],
    )
    .map(drop)
}

fn release_non_letter_held(
    conn: &Connection,
    session_id: &str,
    nonce: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM held_messages
          WHERE nonce = ?2 AND (session_id = ?1 OR sender IS NULL)
            AND NOT EXISTS (SELECT 1 FROM lead_messages WHERE id = ?2 AND state = 'sending')",
        params![session_id, nonce],
    )
    .map(drop)
}

pub(super) fn mark_person_stopped(conn: &Connection, id: &str) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE sessions SET person_stopped_at = ?2 WHERE id = ?1",
        params![id, now_ms()],
    )
}

pub(super) fn drop_shown_held(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM held_messages
          WHERE session_id = ?1 AND author_id IS NOT ?2
            AND nonce IN (SELECT json_extract(payload, '$.clientMessageId') FROM session_events
                           WHERE session_id = ?1 AND kind = 'userMessage')",
        params![id, lead_handoffs::notice_author_id()],
    )
    .map(drop)
}

fn person_stopped(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT person_stopped_at IS NOT NULL FROM sessions WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )
    .optional()
    .map(|stopped| stopped.unwrap_or(false))
}

pub(super) fn drop_persons_held(conn: &Connection, session_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM held_messages WHERE session_id = ?1 AND from_person = 1",
        params![session_id],
    )
    .map(drop)
}

fn held_rows(conn: &rusqlite::Connection, session_id: &str) -> rusqlite::Result<Vec<HeldMessage>> {
    let mut stmt = conn.prepare(
        "SELECT session_id, nonce, text, prompt_name, author_id, author_device, sender, project_path, resent, attachments, from_person
         FROM held_messages WHERE session_id = ?1 ORDER BY rowid",
    )?;
    let rows = stmt.query_map(params![session_id], |row| {
        let sender: Option<String> = row.get(6)?;
        let sender = sender
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
        let attachments: Option<String> = row.get(9)?;
        let author_id: Option<String> = row.get(4)?;
        let author_device: Option<String> = row.get(5)?;
        Ok(HeldMessage {
            session_id: row.get(0)?,
            nonce: row.get(1)?,
            text: row.get(2)?,
            prompt_name: row.get(3)?,
            attachments: attachments
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default(),
            author: author_id
                .zip(author_device)
                .map(|(client_id, device)| ClientRef { client_id, device }),
            sender,
            project_path: row.get(7)?,
            resent: row.get(8)?,
            from_person: row.get(10)?,
        })
    })?;
    rows.collect()
}
