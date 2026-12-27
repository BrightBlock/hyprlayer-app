use hyprlayer_models::{ContextBreakdown, SessionContext};
use rusqlite::{OptionalExtension, params};

use super::Db;
use crate::error::Result;

pub(crate) struct MeasuredContext {
    pub breakdown: ContextBreakdown,
    pub seq: i64,
}

fn breakdown_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContextBreakdown> {
    let rows: String = row.get("rows")?;
    Ok(ContextBreakdown {
        tokens: row.get("tokens")?,
        window: row.get("window")?,
        percent: row.get("percent")?,
        rows: serde_json::from_str(&rows).unwrap_or_default(),
    })
}

impl Db {
    pub(crate) fn session_context(&self, session_id: &str) -> Result<Option<SessionContext>> {
        self.with(|conn| {
            conn.query_row(
                "SELECT tokens, window, percent FROM session_context WHERE session_id = ?1",
                params![session_id],
                |row| {
                    Ok(SessionContext {
                        tokens: row.get("tokens")?,
                        window: Some(row.get("window")?),
                        percent: Some(row.get("percent")?),
                    })
                },
            )
            .optional()
        })
    }

    pub(crate) fn context_breakdown(&self, session_id: &str) -> Result<Option<ContextBreakdown>> {
        self.with(|conn| {
            conn.query_row(
                "SELECT tokens, window, percent, rows FROM session_context WHERE session_id = ?1",
                params![session_id],
                breakdown_of,
            )
            .optional()
        })
    }

    pub(crate) fn take_measured_context(
        &self,
        session_id: &str,
    ) -> Result<Option<MeasuredContext>> {
        self.with(|conn| {
            conn.query_row(
                "DELETE FROM session_context WHERE session_id = ?1
                 RETURNING tokens, window, percent, rows, seq",
                params![session_id],
                |row| {
                    Ok(MeasuredContext {
                        breakdown: breakdown_of(row)?,
                        seq: row.get("seq")?,
                    })
                },
            )
            .optional()
        })
    }

    pub(crate) fn set_measured_context(
        &self,
        session_id: &str,
        measured: &MeasuredContext,
    ) -> Result<()> {
        let MeasuredContext { breakdown, seq } = measured;
        self.with(|conn| {
            let rows = serde_json::to_string(&breakdown.rows)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            conn.execute(
                "INSERT OR REPLACE INTO session_context
                        (session_id, tokens, window, percent, rows, seq, logged_at)
                 SELECT session_id, ?2, ?3, ?4, ?5, seq, created_at FROM session_events
                  WHERE session_id = ?1 AND seq <= ?6 ORDER BY seq DESC LIMIT 1",
                params![
                    session_id,
                    breakdown.tokens,
                    breakdown.window,
                    breakdown.percent,
                    rows,
                    seq
                ],
            )?;
            Ok(())
        })
    }

    // WHY: a server too old to know this table can take a chat on, or rewind it, and leave its row.
    pub(crate) fn drop_outdated_contexts(&self) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "DELETE FROM session_context AS c
                  WHERE NOT EXISTS (SELECT 1 FROM session_events e
                                     WHERE e.session_id = c.session_id AND e.seq = c.seq
                                       AND e.created_at = c.logged_at)
                     OR EXISTS (SELECT 1 FROM session_events e
                                 WHERE e.session_id = c.session_id AND e.seq > c.seq
                                   AND (e.kind IN ('usage', 'compactBoundary')
                                        OR e.kind = 'turnDone'
                                           AND json_extract(e.payload, '$.contextTokens') IS NOT NULL
                                        OR e.kind = 'init'
                                           AND json_extract(e.payload, '$.claudeSessionId') <>
                                               (SELECT json_extract(i.payload, '$.claudeSessionId')
                                                  FROM session_events i
                                                 WHERE i.session_id = c.session_id AND i.kind = 'init'
                                                   AND i.seq <= c.seq
                                                 ORDER BY i.seq DESC LIMIT 1)))",
                [],
            )?;
            Ok(())
        })
    }
}
