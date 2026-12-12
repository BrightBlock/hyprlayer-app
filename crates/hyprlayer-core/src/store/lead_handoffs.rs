//! The record of one Lead taking over from another: what moved, and from whom.

use std::collections::HashSet;

use hyprlayer_models::{AgentCaller, ClientRef};
use rusqlite::{params, Connection, OptionalExtension};

use super::{now_ms, Db};
use crate::error::Result;

/// Longer than any chain of engine switches a project sees; ends a walk over corrupt rows.
const MAX_SUCCESSORS: usize = 1_000;

#[derive(Debug, Clone, PartialEq)]
pub struct LeadHandoff {
    pub seq: i64,
    pub from: String,
    pub to: String,
    pub sessions: Vec<String>,
    pub terminals: Vec<String>,
    pub worktrees: Vec<String>,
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

    /// Who has taken over from a retired Lead. One a person has since resumed leads again.
    pub fn lead_replacement(&self, session_id: &str) -> Result<Option<String>> {
        match self.session_person_stopped(session_id)? {
            true => self.lead_successor(session_id),
            false => Ok(None),
        }
    }

    /// The Lead rows in a workstream that `lead_replacement` names a successor for.
    pub fn replaced_leads(&self, workstream_id: &str) -> Result<HashSet<String>> {
        self.with(|conn| {
            let mut statement = conn.prepare(
                "SELECT DISTINCT h.from_session FROM lead_handoffs h
                   JOIN sessions s ON s.id = h.from_session
                  WHERE s.workstream_id = ?1 AND h.reverted = 0
                    AND s.person_stopped_at IS NOT NULL",
            )?;
            let rows = statement.query_map([workstream_id], |row| row.get(0))?;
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
    let stopped = conn.execute(
        "UPDATE sessions SET person_stopped_at = ?2 WHERE id = ?1",
        params![from, now_ms()],
    )?;
    if stopped != 1 {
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

/// The handoff's source, which holds and leads again.
fn give_back(conn: &Connection, seq: i64) -> rusqlite::Result<String> {
    let (from, to): (String, String) = conn.query_row(
        "UPDATE lead_handoffs SET reverted = 1 WHERE seq = ?1
         RETURNING from_session, to_session",
        [seq],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    move_holdings(conn, &to, &from)?;
    conn.execute(
        "UPDATE sessions SET person_stopped_at = NULL WHERE id = ?1",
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
    conn.execute(
        "UPDATE held_messages SET session_id = ?2, resent = 0
          WHERE session_id = ?1 AND author_id = ?3 AND sender IS NULL",
        params![from, to, notice_author_id()],
    )?;
    Ok(LeadHandoff {
        seq: 0,
        from: from.to_string(),
        to: to.to_string(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Harness;
    use crate::pipeline::Stage;
    use crate::store::{NewSession, NewWorkstream, PtyAgentRow, WorktreeMode};
    use hyprlayer_models::{PtyLaunchSession, SessionOrigin};

    fn db_with_leads(ids: &[&str]) -> (Db, String) {
        let db = Db::open_in_memory().unwrap();
        let workstream = db
            .insert_workstream(NewWorkstream {
                project_path: "/repo".into(),
                title: "t".into(),
                slug: "t-1".into(),
                branch: "b".into(),
                worktree_path: "/wt".into(),
                base_branch: "origin/main".into(),
                worktree_mode: WorktreeMode::Isolated,
            })
            .unwrap()
            .id;
        for id in ids {
            db.insert_session(NewSession {
                id: (*id).into(),
                workstream_id: workstream.clone(),
                stage: Stage::General,
                harness: Harness::Claude,
                cwd: "/wt".into(),
                first_input: None,
            })
            .unwrap();
        }
        (db, workstream)
    }

    fn session(id: &str) -> AgentCaller {
        AgentCaller::Session {
            session_id: id.into(),
        }
    }

    fn parent(db: &Db, id: &str) -> Option<String> {
        db.get_session(id).unwrap().unwrap().parent_session_id
    }

    #[test]
    fn a_handoff_moves_agents_and_worktrees_and_can_be_taken_back() {
        let (db, workstream) = db_with_leads(&["old", "new", "child", "followup"]);
        db.set_session_lineage("child", SessionOrigin::Agent, Some("old"))
            .unwrap();
        db.set_session_lineage("followup", SessionOrigin::User, Some("old"))
            .unwrap();
        db.upsert_pty_agent(&PtyAgentRow {
            terminal_id: "term".into(),
            workstream_id: workstream.clone(),
            engine_id: "claude".into(),
            launch: PtyLaunchSession::default(),
            spawned_by: Some(session("old")),
            depth: 1,
            mode: None,
            provider_session_id: None,
            title: None,
            working: false,
            resumes: 0,
            last_reply: None,
            last_reply_stale: false,
            status: Default::default(),
            pending_tasks: Vec::new(),
            tasks: None,
        })
        .unwrap();
        db.set_lead_worktree_owner(&workstream, "old").unwrap();

        let handoff = db.hand_over_lead("old", "new").unwrap();

        assert_eq!(handoff.sessions, ["child"]);
        assert_eq!(handoff.terminals, ["term"]);
        assert_eq!(handoff.worktrees, std::slice::from_ref(&workstream));
        assert_eq!(parent(&db, "child").as_deref(), Some("new"));
        assert_eq!(parent(&db, "followup").as_deref(), Some("old"));
        assert_eq!(
            db.pty_agent("term").unwrap().unwrap().spawned_by,
            Some(session("new"))
        );
        assert_eq!(
            db.lead_worktree_ids("new").unwrap(),
            std::slice::from_ref(&workstream)
        );
        assert_eq!(db.lead_successor("old").unwrap().as_deref(), Some("new"));

        db.revert_lead_handoff(handoff.seq).unwrap();

        assert_eq!(parent(&db, "child").as_deref(), Some("old"));
        assert_eq!(db.lead_worktree_ids("old").unwrap(), [workstream]);
        assert_eq!(db.lead_successor("old").unwrap(), None);
    }

    #[test]
    fn a_successor_is_the_end_of_the_chain() {
        let (db, _) = db_with_leads(&["a", "b", "c"]);
        db.hand_over_lead("a", "b").unwrap();
        db.hand_over_lead("b", "c").unwrap();
        assert_eq!(db.lead_successor("a").unwrap().as_deref(), Some("c"));
        assert_eq!(db.lead_successor("c").unwrap(), None);
    }

    fn lead_start<'a>(
        turn: &'a crate::store::FirstTurnRecord,
        from: &'a str,
    ) -> crate::store::SessionStart<'a> {
        crate::store::SessionStart {
            model: None,
            effort: None,
            permission_mode: None,
            first_turn: turn,
            origin: SessionOrigin::User,
            parent_session_id: None,
            lead: true,
            takes_over: Some(from),
        }
    }

    fn new_lead(workstream: &str) -> NewSession {
        NewSession {
            id: "new".into(),
            workstream_id: workstream.into(),
            stage: Stage::General,
            harness: Harness::Codex,
            cwd: "/wt".into(),
            first_input: None,
        }
    }

    /// The server can die anywhere around the write, so the row is never seated without its handoff.
    #[test]
    fn a_lead_that_takes_over_is_written_with_its_handoff_or_not_at_all() {
        let (db, workstream) = db_with_leads(&["old", "child"]);
        db.set_session_lineage("child", SessionOrigin::Agent, Some("old"))
            .unwrap();
        let turn = crate::store::FirstTurnRecord {
            text: "hi".into(),
            prompt_name: None,
            client_message_id: "m".into(),
        };

        let refused = db.insert_started_session(new_lead(&workstream), lead_start(&turn, "gone"));
        assert!(refused.is_err());
        assert!(db.get_session("new").unwrap().is_none());

        let (row, handoff) = db
            .insert_started_session(new_lead(&workstream), lead_start(&turn, "old"))
            .unwrap();
        assert!(row.lead && db.get_session("new").unwrap().unwrap().lead);
        assert_eq!(handoff.unwrap().sessions, ["child"]);
        assert_eq!(db.lead_replacement("old").unwrap().as_deref(), Some("new"));
        assert_eq!(parent(&db, "child").as_deref(), Some("new"));
    }

    #[test]
    fn retiring_a_lead_that_never_ran_seats_the_one_it_took_over_from() {
        let (db, _) = db_with_leads(&["old", "new", "child"]);
        db.set_session_lineage("child", SessionOrigin::Agent, Some("old"))
            .unwrap();
        db.hold_message(&crate::store::HeldMessage {
            session_id: "old".into(),
            nonce: "n".into(),
            text: "the child finished".into(),
            prompt_name: None,
            author: Some(hyprlayer_models::session::ClientRef {
                client_id: notice_author_id(),
                device: "hyprlayer".into(),
            }),
            sender: None,
            project_path: None,
            resent: false,
        })
        .unwrap();
        db.hand_over_lead("old", "new").unwrap();
        assert_eq!(db.held_messages("new").unwrap().len(), 1);

        let back = db.retire_unlaunched_lead("new").unwrap();

        assert_eq!(back.as_deref(), Some("old"));
        assert!(db
            .get_session("new")
            .unwrap()
            .unwrap()
            .archived_at
            .is_some());
        assert_eq!(db.lead_replacement("old").unwrap(), None);
        assert!(!db.session_person_stopped("old").unwrap());
        assert_eq!(parent(&db, "child").as_deref(), Some("old"));
        assert_eq!(db.held_messages("old").unwrap().len(), 1);
    }
}
