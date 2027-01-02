use hyprlayer_models::SessionEvent;
use rusqlite::{Transaction, params};

use super::session_event_codec::encode_raw_event;
use super::sessions::{SessionRowMutation, apply_event, next_seq};
use super::{Db, now_ms};
use crate::error::Result;

pub(super) fn drop_reply_pieces(tx: &Transaction<'_>, session_id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM partial_replies WHERE session_id = ?1",
        params![session_id],
    )?;
    Ok(())
}

impl Db {
    pub(crate) fn save_reply_piece(
        &self,
        session_id: &str,
        start: usize,
        text: &str,
    ) -> Result<()> {
        self.with(|conn| {
            conn.prepare_cached(
                "INSERT OR REPLACE INTO partial_replies (session_id, start, text, saved_at)
                 VALUES (?1,?2,?3,?4)",
            )?
            .execute(params![session_id, start as i64, text, now_ms()])?;
            Ok(())
        })
    }

    pub(crate) fn settle_partial_replies(&self) -> Result<usize> {
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let cut: Vec<(String, String, f64)> = tx
                .prepare(
                    "SELECT session_id, group_concat(text, '' ORDER BY start), MAX(saved_at)
                       FROM partial_replies GROUP BY session_id",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (session_id, text, saved_at) in &cut {
                let reply = SessionEvent::AssistantText {
                    text: text.clone(),
                    parent_id: None,
                    injected: false,
                    auth_required: false,
                };
                apply_event(
                    &tx,
                    session_id,
                    next_seq(&tx, session_id)?,
                    reply.kind(),
                    &encode_raw_event(&reply)?,
                    SessionRowMutation {
                        ends_reply: true,
                        ..Default::default()
                    },
                    *saved_at,
                )?;
            }
            tx.commit()?;
            Ok(cut.len())
        })
        .inspect(|_| self.bump_session_events_rev())
    }
}
