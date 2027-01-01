use std::collections::{HashMap, HashSet};

use hyprlayer_models::workstream::{ObservedPr, PrState};
use hyprlayer_models::{
    CutBy, GoalStatus, GoalStep, Harness, LeadQueueState, PermissionMode, PermissionModeOrigin,
    Session, SessionEvent, SessionOrigin, SessionState, Stage,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::Db;
use super::session_event_codec::decode_raw_event;
use crate::chat_agent::ChatAgentSnapshot;
use crate::error::Result;
use crate::pipeline;
use crate::watch::{
    WatchAskKind, WatchOpenAsk, WatchQueueItem, WatchRecentWorkstream, WatchWorkstreamMeta,
};

pub(crate) struct WatchProjectRow {
    pub path: String,
    pub name: String,
}

pub(crate) struct WatchStoreData {
    pub projects: Vec<WatchProjectRow>,
    pub workstreams: HashMap<String, WatchWorkstreamMeta>,
    pub sitting_leads: HashMap<String, String>,
    pub queues: HashMap<String, Vec<WatchQueueItem>>,
    pub last_active_at: HashMap<String, f64>,
    pub active_sessions: Vec<(Session, WatchWorkstreamMeta, Option<WatchOpenAsk>)>,
    pub recent_workstreams: Vec<WatchRecentWorkstream>,
    pub merge_line_projects: Vec<String>,
}

const SESSION_COLS: &str = "id, workstream_id, stage, harness, claude_session_id, cwd, state, \
    model, cost_usd, started_at, ended_at, exit_summary, title, archived_at, origin, \
    parent_session_id, effort, requested_permission_mode, agent_key, agent_name, \
    permission_mode_origin, agent_snapshot, allow_network, \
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

fn is_working(state: SessionState, last_turn_kind: Option<&str>) -> bool {
    match state {
        SessionState::Starting
        | SessionState::AwaitingPermission
        | SessionState::AwaitingQuestion => true,
        SessionState::Running => matches!(last_turn_kind, Some("userMessage" | "commandLifecycle")),
        _ => false,
    }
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
        lead: origin == "lead",
        agent_key,
        agent_name: row.get("agent_name")?,
        agent_exists: None,
        permission_mode_origin,
        agent_helpers,
        allow_network: row.get::<_, i64>("allow_network").unwrap_or(0) != 0,
    })
}

fn needs_open_ask_lookup(session: &Session) -> bool {
    matches!(
        session.state,
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion
    ) || session
        .goal
        .as_ref()
        .is_some_and(|g| g.status == GoalStatus::Running && g.step == Some(GoalStep::Waiting))
}

fn latest_open_ask(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<WatchOpenAsk>> {
    let mut stmt = conn.prepare_cached(
        "SELECT seq, payload, created_at
           FROM session_events
          WHERE session_id = ?1
            AND kind IN ('permissionAsk', 'questionAsk', 'permissionResolved', 'questionAnswered')
          ORDER BY seq DESC",
    )?;
    let mut rows = stmt.query(params![session_id])?;
    let mut resolved: HashSet<String> = HashSet::new();
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        let payload: String = row.get(1)?;
        let created_at: f64 = row.get(2)?;
        let Ok(event) = decode_raw_event(&payload) else {
            continue;
        };
        match event {
            SessionEvent::PermissionResolved { request_id, .. }
            | SessionEvent::QuestionAnswered { request_id, .. } => {
                resolved.insert(request_id);
            }
            SessionEvent::PermissionAsk { request_id, .. } if !resolved.contains(&request_id) => {
                return Ok(Some(WatchOpenAsk {
                    seq,
                    kind: WatchAskKind::Permission,
                    request_id,
                    created_at,
                }));
            }
            SessionEvent::QuestionAsk { request_id, .. } if !resolved.contains(&request_id) => {
                return Ok(Some(WatchOpenAsk {
                    seq,
                    kind: WatchAskKind::Question,
                    request_id,
                    created_at,
                }));
            }
            _ => {}
        }
    }
    Ok(None)
}

fn workstream_meta(
    conn: &Connection,
    workstream_id: &str,
) -> rusqlite::Result<Option<WatchWorkstreamMeta>> {
    conn.query_row(
        "SELECT project_path, title, lead != 0 FROM workstreams WHERE id = ?1",
        params![workstream_id],
        |row| {
            Ok(WatchWorkstreamMeta {
                project_path: row.get(0)?,
                title: row.get(1)?,
                lead: row.get(2)?,
            })
        },
    )
    .optional()
}

impl Db {
    pub(crate) fn watch_store_data(&self, live_session_ids: &[String]) -> Result<WatchStoreData> {
        self.with(|conn| {
            let projects: Vec<WatchProjectRow> = {
                let mut stmt =
                    conn.prepare_cached("SELECT path, name FROM projects ORDER BY position, name")?;
                let rows = stmt.query_map([], |row| {
                    Ok(WatchProjectRow {
                        path: row.get(0)?,
                        name: row.get(1)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };

            let workstreams: HashMap<String, WatchWorkstreamMeta> = {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, project_path, title, lead != 0 FROM workstreams WHERE status = 'active'",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        WatchWorkstreamMeta {
                            project_path: row.get(1)?,
                            title: row.get(2)?,
                            lead: row.get(3)?,
                        },
                    ))
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };

            let sitting_leads: HashMap<String, String> = {
                let mut stmt = conn.prepare_cached(
                    "SELECT w.project_path, s.id
                       FROM sessions s
                       JOIN workstreams w ON w.id = s.workstream_id
                      WHERE w.status = 'active'
                        AND w.lead = 1
                        AND s.origin = 'lead'
                        AND s.archived_at IS NULL
                        AND NOT (s.lead_waits = 1 OR (s.person_stopped_at IS NOT NULL
                            AND EXISTS(SELECT 1 FROM lead_handoffs h
                                        WHERE h.from_session = s.id AND h.reverted = 0)))
                      ORDER BY w.project_path, s.started_at DESC",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                let mut out = HashMap::new();
                for row in rows {
                    let (project_path, session_id) = row?;
                    out.entry(project_path).or_insert(session_id);
                }
                out
            };

            let queues: HashMap<String, Vec<WatchQueueItem>> = {
                let mut stmt = conn.prepare_cached(
                    "SELECT project_path, id, workstream_id, title, state
                       FROM lead_queue
                      WHERE state != 'done'
                      ORDER BY project_path, position, created_at",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        WatchQueueItem {
                            id: row.get(1)?,
                            workstream_id: row.get(2)?,
                            title: row.get(3)?,
                            state: LeadQueueState::parse(&row.get::<_, String>(4)?),
                        },
                    ))
                })?;
                let mut out: HashMap<String, Vec<WatchQueueItem>> = HashMap::new();
                for row in rows {
                    let (project_path, item) = row?;
                    out.entry(project_path).or_default().push(item);
                }
                out
            };

            let last_active_at: HashMap<String, f64> = {
                let mut stmt = conn.prepare_cached(
                    "SELECT w.project_path,
                            MAX(w.created_at) AS ws_at,
                            MAX((SELECT e.created_at FROM session_events e
                                  WHERE e.session_id = s.id
                                  ORDER BY e.seq DESC LIMIT 1)) AS sess_at
                       FROM workstreams w
                       LEFT JOIN sessions s ON s.workstream_id = w.id
                      GROUP BY w.project_path",
                )?;
                let rows = stmt.query_map([], |row| {
                    let path: String = row.get(0)?;
                    let ws_at: Option<f64> = row.get(1)?;
                    let sess_at: Option<f64> = row.get(2)?;
                    let latest = match (ws_at, sess_at) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (Some(a), None) | (None, Some(a)) => Some(a),
                        (None, None) => None,
                    };
                    Ok(latest.map(|at| (path, at)))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .flatten()
                    .collect()
            };

            let mut active_sessions = Vec::with_capacity(live_session_ids.len());
            if !live_session_ids.is_empty() {
                let sql = format!("SELECT {SESSION_COLS} FROM sessions WHERE id = ?1");
                let mut stmt = conn.prepare_cached(&sql)?;
                for id in live_session_ids {
                    let Some(session) = stmt.query_row(params![id], row_to_session).optional()?
                    else {
                        continue;
                    };
                    let meta = match workstreams.get(&session.workstream_id) {
                        Some(meta) => meta.clone(),
                        None => match workstream_meta(conn, &session.workstream_id)? {
                            Some(meta) => meta,
                            None => continue,
                        },
                    };
                    let open_ask = if needs_open_ask_lookup(&session) {
                        latest_open_ask(conn, &session.id)?
                    } else {
                        None
                    };
                    active_sessions.push((session, meta, open_ask));
                }
            }

            let recent_workstreams: Vec<WatchRecentWorkstream> = {
                let mut stmt = conn.prepare_cached(
                    "SELECT w.id, w.project_path, w.title, w.pr_number,
                            w.observed_pr_number, w.observed_pr_state, w.updated_at,
                            s.id, s.title, s.state, s.ended_at, s.person_stopped_at,
                            (SELECT e.created_at FROM session_events e
                              WHERE e.session_id = s.id
                              ORDER BY e.seq DESC LIMIT 1) AS sess_last_at,
                            (SELECT e.payload FROM session_events e
                              WHERE e.session_id = s.id AND e.kind = 'turnDone'
                              ORDER BY e.seq DESC LIMIT 1) AS last_turn_done,
                            (SELECT e.seq FROM session_events e
                              WHERE e.session_id = s.id AND e.kind = 'turnDone'
                              ORDER BY e.seq DESC LIMIT 1) AS last_turn_done_seq,
                            (SELECT e.seq FROM session_events e
                              WHERE e.session_id = s.id AND e.kind = 'userMessage'
                              ORDER BY e.seq DESC LIMIT 1) AS last_user_msg_seq,
                            EXISTS(
                              SELECT 1 FROM session_stops st
                               WHERE st.session_id = s.id
                                 AND st.seq >= COALESCE(
                                   (SELECT e.seq FROM session_events e
                                     WHERE e.session_id = s.id AND e.kind = 'userMessage'
                                     ORDER BY e.seq DESC LIMIT 1),
                                   0
                                 )
                            ) AS has_stop_after_msg
                       FROM workstreams w
                       LEFT JOIN sessions s ON s.id = (
                            SELECT s2.id FROM sessions s2
                             WHERE s2.workstream_id = w.id
                               AND s2.archived_at IS NULL
                               AND s2.origin != 'lead'
                             ORDER BY COALESCE(s2.ended_at, s2.started_at) DESC, s2.rowid DESC
                             LIMIT 1
                       )
                      WHERE w.status = 'active' AND w.lead = 0",
                )?;
                let rows = stmt.query_map([], |row| {
                    let obs_num: Option<u32> = row.get(4)?;
                    let obs_state: Option<String> = row.get(5)?;
                    let observed_pr = match (obs_num, obs_state.as_deref().and_then(PrState::parse))
                    {
                        (Some(number), Some(state)) => Some(ObservedPr { number, state }),
                        _ => None,
                    };
                    let sess_state_raw: Option<String> = row.get(9)?;
                    let person_stopped_at: Option<f64> = row.get(11)?;
                    let last_turn_payload: Option<String> = row.get(13)?;
                    let last_turn_seq: Option<i64> = row.get(14)?;
                    let last_user_seq: Option<i64> = row.get(15)?;
                    let has_stop_after_msg: bool = row.get(16)?;
                    let last_turn_is_current = match (last_turn_seq, last_user_seq) {
                        (Some(turn_seq), Some(user_seq)) => turn_seq >= user_seq,
                        (Some(_), None) => true,
                        (None, _) => false,
                    };
                    let (has_turn_done, last_turn_stopped, last_turn_failed) =
                        if last_turn_is_current {
                            match last_turn_payload
                                .as_deref()
                                .and_then(|raw| decode_raw_event(raw).ok())
                            {
                                Some(SessionEvent::TurnDone {
                                    cut_by,
                                    turn_status,
                                    ..
                                }) => {
                                    let stopped = cut_by.is_some_and(CutBy::is_stop)
                                        || turn_status.as_deref() == Some("interrupted");
                                    let failed =
                                        matches!(turn_status.as_deref(), Some("error" | "failed"));
                                    (true, stopped, failed)
                                }
                                _ => (last_turn_payload.is_some(), false, false),
                            }
                        } else {
                            (false, false, false)
                        };
                    Ok(WatchRecentWorkstream {
                        workstream_id: row.get(0)?,
                        project_path: row.get(1)?,
                        title: row.get(2)?,
                        pr_number: row.get(3)?,
                        observed_pr,
                        updated_at: row.get(6)?,
                        latest_session_id: row.get(7)?,
                        latest_session_title: row.get(8)?,
                        latest_session_state: sess_state_raw.as_deref().map(SessionState::parse),
                        latest_session_ended_at: row.get(10)?,
                        latest_session_event_at: row.get(12)?,
                        person_stopped: person_stopped_at.is_some(),
                        has_turn_done,
                        last_turn_stopped: last_turn_stopped || has_stop_after_msg,
                        last_turn_failed,
                    })
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };

            let merge_line_projects: Vec<String> = {
                let mut stmt = conn.prepare_cached(
                    "SELECT DISTINCT project_path FROM merge_lines ORDER BY project_path",
                )?;
                let rows = stmt.query_map([], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };

            Ok(WatchStoreData {
                projects,
                workstreams,
                sitting_leads,
                queues,
                last_active_at,
                active_sessions,
                recent_workstreams,
                merge_line_projects,
            })
        })
    }
}
