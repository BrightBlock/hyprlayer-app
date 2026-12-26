use hyprlayer_models::{ContextBreakdown, SessionContext};
use rusqlite::{OptionalExtension, params};

use super::Db;
use crate::error::Result;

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
                |row| {
                    let rows: String = row.get("rows")?;
                    Ok(ContextBreakdown {
                        tokens: row.get("tokens")?,
                        window: row.get("window")?,
                        percent: row.get("percent")?,
                        rows: serde_json::from_str(&rows).unwrap_or_default(),
                    })
                },
            )
            .optional()
        })
    }

    pub(crate) fn set_context_breakdown(
        &self,
        session_id: &str,
        breakdown: &ContextBreakdown,
    ) -> Result<()> {
        self.with(|conn| {
            let rows = serde_json::to_string(&breakdown.rows)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            conn.execute(
                "INSERT INTO session_context (session_id, tokens, window, percent, rows)
                 SELECT id, ?2, ?3, ?4, ?5 FROM sessions WHERE id = ?1
                 ON CONFLICT(session_id) DO UPDATE SET
                    tokens = excluded.tokens,
                    window = excluded.window,
                    percent = excluded.percent,
                    rows = excluded.rows",
                params![
                    session_id,
                    breakdown.tokens,
                    breakdown.window,
                    breakdown.percent,
                    rows
                ],
            )?;
            Ok(())
        })
    }

    pub(crate) fn clear_session_context(&self, session_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "DELETE FROM session_context WHERE session_id = ?1",
                params![session_id],
            )?;
            Ok(())
        })
    }
}
