//! The record of one Lead taking over from another: what moved, and from whom.

use std::collections::HashSet;

use hyprlayer_models::{AgentCaller, ClientRef};
use rusqlite::{Connection, OptionalExtension, params};

use super::sessions::{drop_persons_held, drop_shown_held, mark_person_stopped};
use super::{Db, now_ms};
use crate::error::Result;

/// Longer than any chain of engine switches a project sees; ends a walk over corrupt rows.
const MAX_SUCCESSORS: usize = 1_000;

macro_rules! replaced {
    () => {
        "(s.person_stopped_at IS NOT NULL
    AND EXISTS(SELECT 1 FROM lead_handoffs h WHERE h.from_session = s.id AND h.reverted = 0))"
    };
}

// WHY: a row listed again while another Lead sits waits for a message, or the newest row would take the seat.
const GAVE_UP_SEAT: &str = concat!("(s.lead_waits = 1 OR ", replaced!(), ")");
const REPLACED: &str = replaced!();

#[derive(Debug, Clone, PartialEq)]
pub struct LeadHandoff {
    pub seq: i64,
    pub from: String,
    pub to: String,
    pub sessions: Vec<String>,
    pub terminals: Vec<String>,
    pub worktrees: Vec<String>,
    pub notices: usize,
}

impl LeadHandoff {
    fn moves_any(&self) -> bool {
        self.notices > 0
            || [&self.sessions, &self.terminals, &self.worktrees]
                .iter()
                .any(|ids| !ids.is_empty())
    }
}

impl Db {
    /// Retires `from` as a person's stop does, moves the agents it spawned, the worktrees it
    /// owns and what hyprlayer told it to `to`, and records the move.
    pub fn hand_over_lead(&self, from: &str, to: &str) -> Result<LeadHandoff> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let handoff = take_over(&tx, from, to)?;
            tx.commit()?;
            Ok(handoff)
        })
    }

    /// Gives a handoff's source back everything its successor holds and lets it lead again;
    /// the record stays, marked.
    pub fn revert_lead_handoff(&self, seq: i64) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            give_back(&tx, seq)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Archives a Lead row that never conversed, and takes back the handoff that seated it:
    /// the Lead it took over from, if any, leads again.
    pub fn retire_unlaunched_lead(&self, session_id: &str) -> Result<Option<String>> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let seq: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM lead_handoffs WHERE to_session = ?1 AND reverted = 0
                     ORDER BY seq DESC LIMIT 1",
                    [session_id],
                    |row| row.get(0),
                )
                .optional()?;
            let back = seq.map(|seq| give_back(&tx, seq)).transpose()?;
            tx.execute(
                "UPDATE sessions SET archived_at = COALESCE(archived_at, ?2) WHERE id = ?1",
                params![session_id, now_ms()],
            )?;
            tx.commit()?;
            Ok(back)
        })
    }

    pub fn seat_lead(&self, session_id: &str) -> Result<Option<Vec<String>>> {
        let seated = self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let seated = seat(&tx, session_id)?;
            tx.commit()?;
            Ok(seated)
        })?;
        if seated.is_some() {
            self.bump_session_events_rev();
        }
        Ok(seated)
    }

    pub fn clear_lead(&self, session_id: &str) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            mark_person_stopped(&tx, session_id)?;
            drop_persons_held(&tx, session_id)?;
            drop_shown_held(&tx, session_id)?;
            tx.execute(
                "UPDATE sessions SET lead_waits = 1
                  WHERE id = ?1 AND origin = 'lead' AND archived_at IS NULL",
                [session_id],
            )?;
            tx.commit()
        })?;
        self.bump_session_events_rev();
        Ok(())
    }

    pub fn restore_lead(&self, session_id: &str) -> Result<Option<Vec<String>>> {
        let seated = self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let (archived, gave_up): (bool, bool) = tx.query_row(
                &format!(
                    "SELECT s.archived_at IS NOT NULL, {GAVE_UP_SEAT} FROM sessions s WHERE s.id = ?1"
                ),
                [session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if !archived {
                return Ok(None);
            }
            let another_sits = another_lead_sits(&tx, session_id)?;
            let seated = match another_sits || gave_up {
                true => {
                    tx.execute(
                        "UPDATE sessions SET archived_at = NULL, lead_waits = ?2,
                                person_stopped_at = COALESCE(person_stopped_at, ?3)
                          WHERE id = ?1",
                        params![session_id, another_sits, now_ms()],
                    )?;
                    None
                }
                false => seat(&tx, session_id)?,
            };
            tx.commit()?;
            Ok(seated)
        })?;
        self.bump_session_events_rev();
        Ok(seated)
    }

    pub fn lead_replacement(&self, session_id: &str) -> Result<Option<String>> {
        match self.session_person_stopped(session_id)? {
            true => self.lead_successor(session_id),
            false => Ok(None),
        }
    }

    pub fn replaced_leads(&self, workstream_id: &str) -> Result<HashSet<String>> {
        self.with(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT s.id FROM sessions s
                  WHERE s.workstream_id = ?1 AND s.origin = 'lead' AND {GAVE_UP_SEAT}"
            ))?;
            let rows = statement.query_map([workstream_id], |row| row.get(0))?;
            rows.collect()
        })
    }

    pub fn leads_that_left(&self, workstream_id: &str) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT s.id FROM sessions s
                  WHERE s.workstream_id = ?1 AND s.origin = 'lead'
                    AND (s.archived_at IS NOT NULL OR s.lead_waits = 1) AND NOT {REPLACED}
                  ORDER BY s.started_at DESC"
            ))?;
            let rows = statement.query_map([workstream_id], |row| row.get(0))?;
            rows.collect()
        })
    }

    pub fn sitting_lead_id(&self, workstream_id: &str) -> Result<Option<String>> {
        self.with(|conn| sitting_lead_id(conn, workstream_id))
    }

    pub fn lead_seat_waits(&self, workstream_id: &str) -> Result<bool> {
        self.with(|conn| {
            conn.query_row(
                // WHY: once a person archives a later Lead the project has none, but one whose start failed is archived too.
                "SELECT EXISTS(SELECT 1 FROM sessions s
                  WHERE s.workstream_id = ?1 AND s.origin = 'lead' AND s.archived_at IS NULL
                    AND s.lead_waits = 1
                    AND NOT EXISTS(SELECT 1 FROM sessions later
                      WHERE later.workstream_id = s.workstream_id AND later.origin = 'lead'
                        AND later.started_at > s.started_at
                        AND later.claude_session_id IS NOT NULL
                        AND later.archived_at > s.person_stopped_at))",
                [workstream_id],
                |row| row.get(0),
            )
        })
    }

    /// Every Lead row a project ever had, in any workstream: archived, stopped or replaced.
    pub fn project_lead_ids(&self, project_path: &str) -> Result<HashSet<String>> {
        self.with(|conn| {
            let mut statement = conn.prepare(
                "SELECT s.id FROM sessions s JOIN workstreams w ON w.id = s.workstream_id
                  WHERE w.project_path = ?1 AND s.origin = 'lead'",
            )?;
            let rows = statement.query_map([project_path], |row| row.get(0))?;
            rows.collect()
        })
    }

    /// Whether a Lead still holds an agent it spawned or a worktree it owns.
    pub fn lead_holds(&self, session_id: &str) -> Result<bool> {
        self.with(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE parent_session_id = ?1 AND origin = 'agent')
                     OR EXISTS(SELECT 1 FROM pty_agents WHERE spawned_by = ?2)
                     OR EXISTS(SELECT 1 FROM lead_worktree_owners WHERE session_id = ?1 AND revoked = 0)",
                params![session_id, spawner(session_id)?],
                |row| row.get(0),
            )
        })
    }

    /// The Lead now holding what `session_id` led, following later handoffs.
    pub fn lead_successor(&self, session_id: &str) -> Result<Option<String>> {
        self.with(|conn| {
            let mut next = conn.prepare(
                "SELECT to_session FROM lead_handoffs WHERE from_session = ?1 AND reverted = 0
                 ORDER BY seq DESC LIMIT 1",
            )?;
            let mut found: Option<String> = None;
            for _ in 0..MAX_SUCCESSORS {
                let from = found.as_deref().unwrap_or(session_id);
                match next.query_row([from], |row| row.get(0)).optional()? {
                    Some(to) => found = Some(to),
                    None => break,
                }
            }
            Ok(found)
        })
    }
}

pub(super) fn sitting_lead_id(
    conn: &Connection,
    workstream_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        &format!(
            "SELECT s.id FROM sessions s
              WHERE s.workstream_id = ?1 AND s.origin = 'lead'
                AND s.archived_at IS NULL AND NOT {GAVE_UP_SEAT}
              ORDER BY s.started_at DESC LIMIT 1"
        ),
        [workstream_id],
        |row| row.get(0),
    )
    .optional()
}

pub(super) fn project_sitting_lead(
    conn: &Connection,
    project_path: &str,
) -> rusqlite::Result<Option<String>> {
    let main: Option<String> = conn
        .query_row(
            "SELECT id FROM workstreams
              WHERE project_path = ?1 AND status = 'active' AND lead = 1
              ORDER BY created_at LIMIT 1",
            [project_path],
            |row| row.get(0),
        )
        .optional()?;
    match main {
        Some(main) => sitting_lead_id(conn, &main),
        None => Ok(None),
    }
}

pub(super) fn another_lead_sits(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS(
                    SELECT 1 FROM sessions s JOIN sessions me ON me.workstream_id = s.workstream_id
                     WHERE me.id = ?1 AND s.id != me.id AND s.origin = 'lead'
                       AND s.archived_at IS NULL AND NOT {GAVE_UP_SEAT})"
        ),
        [session_id],
        |row| row.get(0),
    )
}

fn seat(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<Vec<String>>> {
    let taken_back = conn.execute(
        "UPDATE lead_handoffs SET reverted = 1 WHERE from_session = ?1 AND reverted = 0",
        [session_id],
    )?;
    let reopened = conn.execute(
        "UPDATE sessions SET archived_at = NULL, lead_waits = 0,
                person_stopped_at = CASE WHEN ?2 OR lead_waits = 1 THEN NULL ELSE person_stopped_at END
          WHERE id = ?1 AND (?2 OR archived_at IS NOT NULL OR lead_waits = 1)",
        params![session_id, taken_back > 0],
    )?;
    let others: Vec<(String, bool)> = conn
        .prepare(&format!(
            "SELECT s.id, s.archived_at IS NULL AND NOT {GAVE_UP_SEAT}
               FROM sessions s JOIN sessions me ON me.workstream_id = s.workstream_id
              WHERE me.id = ?1 AND s.id != me.id AND s.origin = 'lead'"
        ))?
        .query_map([session_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut from = Vec::new();
    for (other, sat) in others {
        let moved = match sat {
            true => take_over(conn, &other, session_id)?,
            false => move_holdings(conn, &other, session_id)?,
        };
        if sat || moved.moves_any() {
            from.push(other);
        }
    }
    Ok((reopened > 0 || !from.is_empty()).then_some(from))
}

/// How `pty_agents.spawned_by` names a session.
fn spawner(id: &str) -> rusqlite::Result<String> {
    serde_json::to_string(&AgentCaller::Session {
        session_id: id.to_string(),
    })
    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))
}

/// How `held_messages.author_id` names hyprlayer, the author of every notice.
pub fn notice_author_id() -> String {
    format!("{}hyprlayer", ClientRef::AGENT_PREFIX)
}

/// One write with the caller's: `to` holds everything once it commits, `from` nothing.
pub(super) fn take_over(conn: &Connection, from: &str, to: &str) -> rusqlite::Result<LeadHandoff> {
    if mark_person_stopped(conn, from)? != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    let moved = move_holdings(conn, from, to)?;
    let json = |ids: &[String]| serde_json::json!(ids).to_string();
    conn.execute(
        "INSERT INTO lead_handoffs (from_session, to_session, at, sessions, terminals, worktrees)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            from,
            to,
            now_ms(),
            json(&moved.sessions),
            json(&moved.terminals),
            json(&moved.worktrees)
        ],
    )?;
    Ok(LeadHandoff {
        seq: conn.last_insert_rowid(),
        ..moved
    })
}

// WHY: a cleared Lead gets its agents back, never its seat, or the next message would resume it.
fn give_back(conn: &Connection, seq: i64) -> rusqlite::Result<String> {
    let (from, to): (String, String) = conn.query_row(
        "UPDATE lead_handoffs SET reverted = 1 WHERE seq = ?1
         RETURNING from_session, to_session",
        [seq],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    move_holdings(conn, &to, &from)?;
    conn.execute(
        "UPDATE sessions SET person_stopped_at = NULL WHERE id = ?1 AND lead_waits = 0",
        [&from],
    )?;
    Ok(from)
}

fn move_holdings(conn: &Connection, from: &str, to: &str) -> rusqlite::Result<LeadHandoff> {
    let ids = |sql: &str, old: &str, new: &str| -> rusqlite::Result<Vec<String>> {
        let mut statement = conn.prepare(sql)?;
        let rows = statement.query_map([old, new], |row| row.get(0))?;
        rows.collect()
    };
    let notices = conn.execute(
        "UPDATE held_messages SET session_id = ?2, resent = 0
          WHERE session_id = ?1 AND author_id = ?3 AND sender IS NULL",
        params![from, to, notice_author_id()],
    )?;
    Ok(LeadHandoff {
        seq: 0,
        from: from.to_string(),
        to: to.to_string(),
        notices,
        sessions: ids(
            "UPDATE sessions SET parent_session_id = ?2
             WHERE parent_session_id = ?1 AND origin = 'agent' RETURNING id",
            from,
            to,
        )?,
        terminals: ids(
            "UPDATE pty_agents SET spawned_by = ?2 WHERE spawned_by = ?1 RETURNING terminal_id",
            &spawner(from)?,
            &spawner(to)?,
        )?,
        worktrees: ids(
            "UPDATE lead_worktree_owners SET session_id = ?2
             WHERE session_id = ?1 AND revoked = 0 RETURNING workstream_id",
            from,
            to,
        )?,
    })
}
