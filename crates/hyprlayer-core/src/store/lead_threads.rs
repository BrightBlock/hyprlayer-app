use std::collections::BTreeMap;

use hyprlayer_models::{
    LEAD_UNATTENDED_MAX, LeadEvent, LeadHandoverState, LeadHandoverUpdate, LeadMessageKind,
    LeadMessageState, LeadReviewDecision, LeadReviewReason, LeadRisk,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{Db, now_ms};
use crate::error::{CoreError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClearedBy {
    Modes,
    Thread,
    User,
    Report,
}

impl ClearedBy {
    fn as_str(self) -> &'static str {
        match self {
            ClearedBy::Modes => "modes",
            ClearedBy::Thread => "thread",
            ClearedBy::User => "user",
            ClearedBy::Report => "report",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StoredThread {
    pub id: String,
    pub projects: [String; 2],
    pub subject: String,
    pub allowed: bool,
    pub waiting: u32,
    pub handover: Option<LeadHandoverState>,
    pub active_handover: bool,
    pub working: bool,
    pub last_seq: i64,
    pub updated_at: f64,
}

impl StoredThread {
    pub(crate) fn other(&self, project: &str) -> Option<&str> {
        match &self.projects {
            [a, b] if a == project => Some(b),
            [a, b] if b == project => Some(a),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StoredMessage {
    pub id: String,
    pub thread_id: String,
    pub kind: LeadMessageKind,
    pub from_project: String,
    pub to_project: String,
    pub from_session: Option<String>,
    pub reply_to: Option<String>,
    pub replaces: Option<String>,
    pub title: Option<String>,
    pub summary: String,
    pub text: String,
    pub risks: Vec<LeadRisk>,
    pub state: LeadMessageState,
    pub review: Option<LeadReviewReason>,
    pub cleared_by: Option<String>,
    pub decided_at: Option<f64>,
    pub reason: Option<String>,
    pub handover: Option<LeadHandoverState>,
    pub handover_reason: Option<String>,
    pub event: Option<LeadEvent>,
    pub created_at: f64,
    pub read_by: Option<String>,
}

impl StoredMessage {
    pub(crate) fn waits_for(&self) -> Option<LeadReviewReason> {
        match (self.state, self.handover) {
            (LeadMessageState::Waiting, _) => Some(self.review.unwrap_or(LeadReviewReason::Marked)),
            (_, Some(LeadHandoverState::SentBack)) => Some(LeadReviewReason::SentBack),
            _ => None,
        }
    }

    pub(crate) fn name(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.summary)
    }
}

pub(crate) struct NewLeadMessage {
    pub thread_id: Option<String>,
    pub from_project: String,
    pub to_project: String,
    pub from_session: String,
    pub reply_to: Option<String>,
    pub replaces: Option<String>,
    pub title: Option<String>,
    pub summary: String,
    pub text: String,
    pub risks: Vec<LeadRisk>,
}

struct Asked {
    kind: LeadMessageKind,
    marked: bool,
    replaces_sent_back: bool,
    both_bypass: bool,
    thread_allowed: bool,
    unattended: u32,
}

fn gate(asked: &Asked) -> std::result::Result<ClearedBy, LeadReviewReason> {
    match asked {
        Asked {
            kind: LeadMessageKind::Report,
            ..
        } => Ok(ClearedBy::Report),
        Asked { marked: true, .. } => Err(LeadReviewReason::Marked),
        Asked {
            replaces_sent_back: true,
            ..
        } => Err(LeadReviewReason::SentBack),
        Asked { unattended, .. } if *unattended >= LEAD_UNATTENDED_MAX => {
            Err(LeadReviewReason::Unattended)
        }
        Asked {
            both_bypass: true, ..
        } => Ok(ClearedBy::Modes),
        Asked {
            kind: LeadMessageKind::Message,
            thread_allowed: true,
            ..
        } => Ok(ClearedBy::Thread),
        _ => Err(LeadReviewReason::Modes),
    }
}

fn invalid(detail: impl Into<String>) -> CoreError {
    CoreError::LeadThreadInvalid {
        detail: detail.into(),
    }
}

fn waits_for_user(detail: &str) -> CoreError {
    CoreError::AgentControlDenied {
        detail: detail.into(),
    }
}

const MESSAGE: &str = "id, thread_id, kind, from_project, to_project, from_session, reply_to, \
     replaces, title, summary, text, risks, state, review, cleared_by, decided_at, reason, \
     handover, handover_reason, event, created_at, read_by";

fn message(row: &Row) -> rusqlite::Result<StoredMessage> {
    let word = |at: usize| row.get::<_, Option<String>>(at);
    let risks: Vec<String> =
        serde_json::from_str(&row.get::<_, String>(11)?).unwrap_or_else(|_| vec![String::new()]);
    Ok(StoredMessage {
        id: row.get(0)?,
        thread_id: row.get(1)?,
        kind: LeadMessageKind::parse(&row.get::<_, String>(2)?),
        from_project: row.get(3)?,
        to_project: row.get(4)?,
        from_session: row.get(5)?,
        reply_to: row.get(6)?,
        replaces: row.get(7)?,
        title: row.get(8)?,
        summary: row.get(9)?,
        text: row.get(10)?,
        risks: risks.iter().map(|risk| LeadRisk::parse(risk)).collect(),
        state: LeadMessageState::parse(&row.get::<_, String>(12)?),
        review: word(13)?.as_deref().map(LeadReviewReason::parse),
        cleared_by: row.get(14)?,
        decided_at: row.get(15)?,
        reason: row.get(16)?,
        handover: word(17)?.as_deref().map(LeadHandoverState::parse),
        handover_reason: row.get(18)?,
        event: word(19)?.as_deref().and_then(LeadEvent::try_parse),
        created_at: row.get(20)?,
        read_by: row.get(21)?,
    })
}

fn get(conn: &Connection, id: &str) -> rusqlite::Result<Option<StoredMessage>> {
    conn.query_row(
        &format!("SELECT {MESSAGE} FROM lead_messages WHERE id = ?1"),
        [id],
        message,
    )
    .optional()
}

const THREAD: &str = "SELECT t.id, t.project_a, t.project_b,
    COALESCE((SELECT m.title FROM lead_messages m WHERE m.thread_id = t.id
        AND m.title IS NOT NULL ORDER BY m.seq LIMIT 1), t.subject),
    t.allowed,
    (SELECT COUNT(*) FROM lead_messages m WHERE m.thread_id = t.id
        AND (m.state = 'waiting' OR m.handover = 'sent_back')),
    (SELECT m.handover FROM lead_messages m WHERE m.thread_id = t.id
        AND m.handover IS NOT NULL ORDER BY m.seq DESC LIMIT 1),
    EXISTS(SELECT 1 FROM lead_messages m WHERE m.thread_id = t.id
        AND m.handover IN ('accepted', 'blocked')),
    EXISTS(SELECT 1 FROM lead_queue q JOIN lead_messages m ON m.id = q.handover_id
        WHERE m.thread_id = t.id AND q.state = 'running'),
    COALESCE((SELECT MAX(m.seq) FROM lead_messages m WHERE m.thread_id = t.id), 0),
    COALESCE((SELECT MAX(m.created_at) FROM lead_messages m WHERE m.thread_id = t.id), t.created_at)
        AS updated
    FROM lead_threads t";

fn sending(conn: &Connection, id: &str) -> rusqlite::Result<Option<StoredMessage>> {
    Ok(get(conn, id)?.filter(|m| m.state == LeadMessageState::Sending))
}

fn lapsed(
    conn: &Connection,
    message: &StoredMessage,
    both_bypass: bool,
) -> rusqlite::Result<Option<LeadReviewReason>> {
    if matches!(message.cleared_by.as_deref(), Some("user" | "report")) {
        return Ok(None);
    }
    let allowed = get_thread(conn, &message.thread_id)?.is_some_and(|thread| thread.allowed);
    Ok(gate(&Asked {
        kind: message.kind,
        marked: !message.risks.is_empty(),
        replaces_sent_back: false,
        both_bypass,
        thread_allowed: allowed,
        unattended: 0,
    })
    .err())
}

fn thread(row: &Row) -> rusqlite::Result<StoredThread> {
    Ok(StoredThread {
        id: row.get(0)?,
        projects: [row.get(1)?, row.get(2)?],
        subject: row.get(3)?,
        allowed: row.get(4)?,
        waiting: row.get(5)?,
        handover: row
            .get::<_, Option<String>>(6)?
            .as_deref()
            .map(LeadHandoverState::parse),
        active_handover: row.get(7)?,
        working: row.get(8)?,
        last_seq: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn get_thread(conn: &Connection, id: &str) -> rusqlite::Result<Option<StoredThread>> {
    conn.query_row(&format!("{THREAD} WHERE t.id = ?1"), [id], thread)
        .optional()
}

fn pair<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    if a <= b { (a, b) } else { (b, a) }
}

fn unattended(conn: &Connection, a: &str, b: &str) -> rusqlite::Result<u32> {
    let (a, b) = pair(a, b);
    Ok(conn
        .query_row(
            "SELECT unattended FROM lead_pairs WHERE project_a = ?1 AND project_b = ?2",
            [a, b],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn count_unattended(conn: &Connection, a: &str, b: &str) -> rusqlite::Result<()> {
    let (a, b) = pair(a, b);
    conn.execute(
        "INSERT INTO lead_pairs (project_a, project_b, unattended) VALUES (?1, ?2, 1)
         ON CONFLICT (project_a, project_b) DO UPDATE SET unattended = unattended + 1",
        [a, b],
    )
    .map(|_| ())
}

fn attended(conn: &Connection, a: &str, b: &str) -> rusqlite::Result<()> {
    let (a, b) = pair(a, b);
    conn.execute(
        "UPDATE lead_pairs SET unattended = 0 WHERE project_a = ?1 AND project_b = ?2",
        [a, b],
    )
    .map(|_| ())
}

fn clear(conn: &Connection, id: &str, by: ClearedBy) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE lead_messages SET state = 'sending', review = NULL, cleared_by = ?2,
                send_order = (SELECT COALESCE(MAX(send_order), 0) + 1 FROM lead_messages)
          WHERE id = ?1",
        params![id, by.as_str()],
    )
    .map(|_| ())
}

pub(super) fn record_lead_message_read(
    conn: &Connection,
    id: &str,
    by: &str,
    lead_enabled: bool,
) -> rusqlite::Result<Option<(String, String, String)>> {
    let Some(message) = sending(conn, id)? else {
        return Ok(None);
    };
    let sits = lead_enabled
        && super::lead_handoffs::project_sitting_lead(conn, &message.to_project)?.as_deref()
            == Some(by);
    conn.execute(
        "UPDATE lead_messages
            SET read_by = ?2, state = CASE WHEN ?3 THEN 'delivered' ELSE state END
          WHERE id = ?1 AND state = 'sending'",
        params![id, by, sits],
    )?;
    Ok(Some((
        message.thread_id,
        message.from_project,
        message.to_project,
    )))
}

fn forget_held(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM held_messages WHERE nonce = ?1", [id])
        .map(|_| ())
}

struct Report<'a> {
    about: &'a StoredMessage,
    from: &'a str,
    to: &'a str,
    from_session: Option<&'a str>,
    event: LeadEvent,
    reason: Option<&'a str>,
    text: String,
}

fn report(conn: &Connection, report: Report) -> rusqlite::Result<()> {
    let id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO lead_messages (id, thread_id, kind, from_project, to_project, from_session,
                                    reply_to, summary, text, state, event, reason, created_at)
         VALUES (?1, ?2, 'report', ?3, ?4, ?5, ?6, ?7, ?7, 'declined', ?8, ?9, ?10)",
        params![
            id,
            report.about.thread_id,
            report.from,
            report.to,
            report.from_session,
            report.about.id,
            report.text,
            report.event.as_str(),
            report.reason,
            now_ms()
        ],
    )?;
    match is_here(conn, report.to)? {
        true => clear(conn, &id, ClearedBy::Report),
        false => Ok(()),
    }
}

fn project_name(conn: &Connection, path: &str) -> rusqlite::Result<String> {
    let name: Option<String> = conn.query_row(
        "SELECT COALESCE(
            (SELECT name FROM projects WHERE path = ?1),
            (SELECT removed_a FROM lead_threads WHERE project_a = ?1 AND removed_a IS NOT NULL LIMIT 1),
            (SELECT removed_b FROM lead_threads WHERE project_b = ?1 AND removed_b IS NOT NULL LIMIT 1))",
        [path],
        |row| row.get(0),
    )?;
    Ok(name.unwrap_or_else(|| "that project".into()))
}

fn is_here(conn: &Connection, project: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE path = ?1)",
        [project],
        |row| row.get(0),
    )
}

fn because(reason: Option<&str>) -> String {
    reason.map(|why| format!(": {why}")).unwrap_or_default()
}

fn set_handover(
    conn: &Connection,
    id: &str,
    state: LeadHandoverState,
    reason: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE lead_messages SET handover = ?2, handover_reason = COALESCE(?3, handover_reason)
          WHERE id = ?1",
        params![id, state.as_str(), reason],
    )
    .map(|_| ())
}

fn tell_asker(
    conn: &Connection,
    handover: &StoredMessage,
    state: LeadHandoverState,
    reason: Option<&str>,
    by: Option<&str>,
) -> rusqlite::Result<()> {
    let them = project_name(conn, &handover.to_project)?;
    let (title, why) = (handover.name(), because(reason));
    let (event, text) = match state {
        LeadHandoverState::Accepted => (
            LeadEvent::Accepted,
            format!("{them} accepted \"{title}\". It is in their queue{why}."),
        ),
        LeadHandoverState::Done => (
            LeadEvent::Done,
            format!("{them} finished \"{title}\"{why}."),
        ),
        LeadHandoverState::Blocked => (
            LeadEvent::Blocked,
            format!("{them} is blocked on \"{title}\"{why}."),
        ),
        LeadHandoverState::Declined => (
            LeadEvent::Declined,
            format!("{them} declined \"{title}\"{why}."),
        ),
        LeadHandoverState::SentBack => (
            LeadEvent::SentBack,
            format!("{them} sent \"{title}\" back{why}. The user decides whether it goes ahead."),
        ),
        LeadHandoverState::Removed => (
            LeadEvent::Removed,
            format!(
                "\"{title}\" was removed from {them}'s queue. Work already running there was not stopped."
            ),
        ),
        LeadHandoverState::Offered => return Ok(()),
    };
    report(
        conn,
        Report {
            about: handover,
            from: &handover.to_project,
            to: &handover.from_project,
            from_session: by,
            event,
            reason,
            text,
        },
    )
}

pub(super) enum QueueMove {
    Started,
    Done,
    Removed,
}

pub(super) fn queue_moved(
    conn: &Connection,
    handover_id: &str,
    moved: QueueMove,
    in_workstream: bool,
) -> rusqlite::Result<()> {
    let Some(handover) = get(conn, handover_id)? else {
        return Ok(());
    };
    if in_workstream && !matches!(moved, QueueMove::Removed) {
        attended(conn, &handover.from_project, &handover.to_project)?;
    }
    let to = match (moved, handover.handover) {
        (QueueMove::Done, Some(LeadHandoverState::Accepted | LeadHandoverState::Blocked)) => {
            LeadHandoverState::Done
        }
        (QueueMove::Removed, Some(LeadHandoverState::Accepted | LeadHandoverState::Blocked)) => {
            LeadHandoverState::Removed
        }
        _ => return Ok(()),
    };
    set_handover(conn, handover_id, to, None)?;
    tell_asker(conn, &handover, to, None, None)
}

const REMOVED: &str = "that project was removed from hyprlayer";

pub(super) fn project_removed(
    conn: &Connection,
    path: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    conn.execute(
        "DELETE FROM lead_threads
          WHERE ?1 IN (project_a, project_b)
            AND NOT EXISTS (SELECT 1 FROM projects p
                             WHERE p.path IN (project_a, project_b) AND p.path != ?1)",
        [path],
    )?;
    conn.execute(
        "UPDATE lead_threads
            SET allowed = 0,
                removed_a = CASE project_a WHEN ?1 THEN p.name ELSE removed_a END,
                removed_b = CASE project_b WHEN ?1 THEN p.name ELSE removed_b END
           FROM projects p
          WHERE p.path = ?1 AND ?1 IN (project_a, project_b)",
        [path],
    )?;
    let open: Vec<StoredMessage> = conn
        .prepare(&format!(
            "SELECT {MESSAGE} FROM lead_messages
              WHERE ?1 IN (from_project, to_project)
                AND (state IN ('waiting', 'sending')
                     OR handover IN ('offered', 'sent_back', 'accepted', 'blocked'))
              ORDER BY seq"
        ))?
        .query_map([path], message)?
        .collect::<rusqlite::Result<_>>()?;
    for message in &open {
        close(conn, message, path)?;
    }
    conn.prepare(
        "SELECT id, CASE project_a WHEN ?1 THEN project_b ELSE project_a END
           FROM lead_threads WHERE ?1 IN (project_a, project_b)",
    )?
    .query_map([path], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

fn close(conn: &Connection, message: &StoredMessage, removed: &str) -> rusqlite::Result<()> {
    use LeadHandoverState as State;
    let report_to_the_other = message.kind == LeadMessageKind::Report
        && message.to_project != removed
        && message.state == LeadMessageState::Sending;
    if report_to_the_other {
        return Ok(());
    }
    let unsent = matches!(
        message.state,
        LeadMessageState::Waiting | LeadMessageState::Sending
    );
    let theirs = message.to_project == removed;
    let handover = match message.handover {
        Some(State::Accepted | State::Blocked) if !theirs => return Ok(()),
        Some(State::Offered | State::SentBack | State::Accepted | State::Blocked) => {
            Some(State::Removed)
        }
        other => other,
    };
    conn.execute(
        "UPDATE lead_messages
            SET state = CASE WHEN ?2 THEN 'declined' ELSE state END,
                reason = CASE WHEN ?2 AND kind != 'report' THEN ?3 ELSE reason END,
                review = NULL, handover = ?4,
                handover_reason = CASE WHEN ?4 IS NULL THEN NULL ELSE ?3 END
          WHERE id = ?1",
        params![message.id, unsent, REMOVED, handover.map(State::as_str)],
    )?;
    forget_held(conn, &message.id)?;
    if !theirs || message.kind == LeadMessageKind::Report {
        return Ok(());
    }
    let (name, event) = (
        message.name(),
        if unsent {
            LeadEvent::Undelivered
        } else {
            LeadEvent::Removed
        },
    );
    report(
        conn,
        Report {
            about: message,
            from: removed,
            to: &message.from_project,
            from_session: None,
            event,
            reason: Some(REMOVED),
            text: match event {
                LeadEvent::Undelivered => format!("\"{name}\" was not delivered: {REMOVED}."),
                _ => format!("\"{name}\" won't be done there: {REMOVED}."),
            },
        },
    )
}

fn replaced(conn: &Connection, new: &NewLeadMessage) -> Result<bool> {
    let Some(id) = &new.replaces else {
        return Ok(false);
    };
    let old = get(conn, id)?
        .filter(|old| {
            old.kind == LeadMessageKind::Handover
                && old.from_project == new.from_project
                && old.to_project == new.to_project
        })
        .ok_or_else(|| invalid(format!("no handover {id} of yours to that project")))?;
    if new.title.is_none() {
        return Err(invalid("only a handover replaces a handover"));
    }
    let open = matches!(
        old.handover,
        Some(LeadHandoverState::Offered | LeadHandoverState::SentBack)
    );
    if !open || old.state == LeadMessageState::Declined {
        return Err(invalid(format!(
            "handover {id} is {}, so it can't be replaced; message them instead",
            old.handover.map_or("declined", LeadHandoverState::as_str)
        )));
    }
    let awaited_user = old
        .waits_for()
        .is_some_and(|why| why != LeadReviewReason::Modes)
        || old.handover_reason.is_some();
    conn.execute(
        "UPDATE lead_messages
            SET handover = 'declined', handover_reason = 'replaced by a newer handover',
                state = CASE state WHEN 'delivered' THEN state ELSE 'declined' END,
                review = NULL, reason = 'replaced by a newer handover'
          WHERE id = ?1",
        [id],
    )?;
    forget_held(conn, id)?;
    Ok(awaited_user)
}

impl Db {
    pub(crate) fn send_lead_message(
        &self,
        new: NewLeadMessage,
        both_bypass: bool,
    ) -> Result<StoredMessage> {
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            if !is_here(&tx, &new.from_project)? || !is_here(&tx, &new.to_project)? {
                return Err(invalid("that project was removed"));
            }
            let replaces_sent_back = replaced(&tx, &new)?;
            let thread_id = match &new.thread_id {
                Some(id) => id.clone(),
                None => {
                    let id = uuid::Uuid::new_v4().to_string();
                    tx.execute(
                        "INSERT INTO lead_threads (id, project_a, project_b, subject, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            id,
                            new.from_project,
                            new.to_project,
                            new.title.as_ref().unwrap_or(&new.summary),
                            now_ms()
                        ],
                    )?;
                    id
                }
            };
            let allowed = get_thread(&tx, &thread_id)?.is_some_and(|thread| thread.allowed);
            let kind = match new.title {
                Some(_) => LeadMessageKind::Handover,
                None => LeadMessageKind::Message,
            };
            let gate = gate(&Asked {
                kind,
                marked: !new.risks.is_empty(),
                replaces_sent_back,
                both_bypass,
                thread_allowed: allowed,
                unattended: unattended(&tx, &new.from_project, &new.to_project)?,
            });
            let id = uuid::Uuid::new_v4().to_string();
            let risks: Vec<&str> = new.risks.iter().map(|risk| risk.as_str()).collect();
            tx.execute(
                "INSERT INTO lead_messages (id, thread_id, kind, from_project, to_project,
                    from_session, reply_to, replaces, title, summary, text, risks, state, review,
                    handover, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'waiting', ?13, ?14, ?15)",
                params![
                    id,
                    thread_id,
                    kind.as_str(),
                    new.from_project,
                    new.to_project,
                    new.from_session,
                    new.reply_to,
                    new.replaces,
                    new.title,
                    new.summary,
                    new.text,
                    serde_json::json!(risks).to_string(),
                    gate.as_ref().err().map(|why| why.as_str()),
                    (kind == LeadMessageKind::Handover)
                        .then(|| LeadHandoverState::Offered.as_str()),
                    now_ms()
                ],
            )?;
            if let Ok(by) = gate {
                clear(&tx, &id, by)?;
                count_unattended(&tx, &new.from_project, &new.to_project)?;
            }
            let sent = get(&tx, &id)?.ok_or_else(|| invalid("the message was not stored"))?;
            tx.commit()?;
            Ok(sent)
        })
    }

    pub(crate) fn decide_lead_review(
        &self,
        id: &str,
        decision: LeadReviewDecision,
        by: Option<&str>,
        note: Option<&str>,
    ) -> Result<StoredMessage> {
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let message = get(&tx, id)?.ok_or_else(|| invalid("that message is gone"))?;
            let why = message
                .waits_for()
                .ok_or_else(|| invalid("that was already decided"))?;
            let unsent = message.state == LeadMessageState::Waiting;
            tx.execute(
                "UPDATE lead_messages SET decided_at = ?2, decided_by = ?3 WHERE id = ?1",
                params![id, now_ms(), by],
            )?;
            attended(&tx, &message.from_project, &message.to_project)?;
            match (decision, unsent) {
                (LeadReviewDecision::Approve | LeadReviewDecision::ApproveThread, true) => {
                    clear(&tx, id, ClearedBy::User)?;
                    let covers = decision == LeadReviewDecision::ApproveThread
                        && message.kind == LeadMessageKind::Message
                        && why == LeadReviewReason::Modes;
                    if covers {
                        tx.execute(
                            "UPDATE lead_threads SET allowed = 1 WHERE id = ?1",
                            [&message.thread_id],
                        )?;
                    }
                }
                (LeadReviewDecision::Approve | LeadReviewDecision::ApproveThread, false) => {
                    set_handover(&tx, id, LeadHandoverState::Offered, None)?;
                    let text = format!(
                        "The user approved \"{}\", which you sent back.",
                        message.name()
                    );
                    report(
                        &tx,
                        Report {
                            about: &message,
                            from: &message.from_project,
                            to: &message.to_project,
                            from_session: None,
                            event: LeadEvent::UserApproved,
                            reason: None,
                            text,
                        },
                    )?;
                }
                (LeadReviewDecision::Decline, _) => {
                    if unsent {
                        tx.execute(
                            "UPDATE lead_messages SET state = 'declined', review = NULL, reason = ?2
                              WHERE id = ?1",
                            params![id, note],
                        )?;
                    }
                    if message.handover.is_some() {
                        set_handover(&tx, id, LeadHandoverState::Declined, note)?;
                    }
                    let text =
                        format!("The user declined \"{}\"{}.", message.name(), because(note));
                    let told = [
                        Some((&message.to_project, &message.from_project)),
                        (!unsent).then_some((&message.from_project, &message.to_project)),
                    ];
                    for (from, to) in told.into_iter().flatten() {
                        report(
                            &tx,
                            Report {
                                about: &message,
                                from,
                                to,
                                from_session: None,
                                event: LeadEvent::UserDeclined,
                                reason: note,
                                text: text.clone(),
                            },
                        )?;
                    }
                }
            }
            let decided = get(&tx, id)?.ok_or_else(|| invalid("that message is gone"))?;
            tx.commit()?;
            Ok(decided)
        })
    }

    pub(crate) fn update_lead_handover(
        &self,
        project: &str,
        id: &str,
        update: LeadHandoverUpdate,
        reason: Option<&str>,
        by: &str,
    ) -> Result<(StoredMessage, bool)> {
        use LeadHandoverState as State;
        use LeadHandoverUpdate as Update;
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let handover = get(&tx, id)?
                .filter(|m| m.kind == LeadMessageKind::Handover && m.to_project == project)
                .filter(|m| m.state != LeadMessageState::Declined)
                .ok_or_else(|| invalid(format!("no handover {id} was given to this project")))?;
            if handover.state == LeadMessageState::Waiting {
                return Err(waits_for_user(
                    "that handover waits for the user, so nothing can be done with it yet",
                ));
            }
            if handover.state == LeadMessageState::Sending {
                return Err(invalid("that handover is still on its way to you"));
            }
            let now = handover.handover.unwrap_or(State::SentBack);
            let approved_after_return =
                now == State::Offered && handover.handover_reason.is_some();
            let to = match (now, update) {
                (State::Accepted, Update::Accepted)
                | (State::SentBack, Update::NeedsUser)
                | (State::Declined, Update::Declined)
                | (State::Done, Update::Done) => return Ok((handover, false)),
                (State::Blocked, Update::Blocked)
                    if reason == handover.handover_reason.as_deref() =>
                {
                    return Ok((handover, false));
                }
                (State::SentBack, _) => {
                    return Err(waits_for_user(
                        "you sent that handover back, so it waits for the user; you hear when they decide",
                    ));
                }
                (State::Offered, Update::NeedsUser) if approved_after_return => {
                    return Err(invalid(
                        "the user already approved that handover after you sent it back: accept or decline it",
                    ));
                }
                (State::Offered, Update::Accepted) => State::Accepted,
                (State::Offered, Update::NeedsUser) => State::SentBack,
                (State::Offered, Update::Declined) => State::Declined,
                (State::Accepted | State::Blocked, Update::Done) => State::Done,
                (State::Accepted | State::Blocked, Update::Blocked) => State::Blocked,
                (State::Offered, Update::Done | Update::Blocked) => {
                    return Err(invalid("accept that handover first"));
                }
                (now, _) => {
                    return Err(invalid(format!("that handover is already {}", now.as_str())));
                }
            };
            if reason.is_none() && matches!(to, State::SentBack | State::Declined | State::Blocked) {
                return Err(invalid("say why, in `reason`"));
            }
            set_handover(&tx, id, to, reason)?;
            match to {
                State::Accepted => {
                    tx.execute(
                        "INSERT INTO lead_queue (id, project_path, title, summary, position, created_at, handover_id)
                         VALUES (?1, ?2, ?3, ?4,
                                 (SELECT COALESCE(MAX(position) + 1, 0) FROM lead_queue WHERE project_path = ?2),
                                 ?5, ?6)",
                        params![
                            uuid::Uuid::new_v4().to_string(),
                            project,
                            handover.name(),
                            handover.summary,
                            now_ms(),
                            id
                        ],
                    )?;
                }
                State::SentBack => {
                    tx.execute("UPDATE lead_messages SET decided_at = NULL WHERE id = ?1", [id])?;
                }
                State::Done => {
                    let started: Option<Option<String>> = tx
                        .query_row(
                            "UPDATE lead_queue SET state = 'done' WHERE handover_id = ?1
                             RETURNING workstream_id",
                            [id],
                            |row| row.get(0),
                        )
                        .optional()?;
                    if started.flatten().is_some() {
                        attended(&tx, &handover.from_project, &handover.to_project)?;
                    }
                }
                _ => {}
            }
            tell_asker(&tx, &handover, to, reason, Some(by))?;
            let updated = get(&tx, id)?.ok_or_else(|| invalid("that handover is gone"))?;
            tx.commit()?;
            Ok((updated, true))
        })
    }

    pub(crate) fn allow_lead_thread(&self, id: &str, allowed: bool) -> Result<StoredThread> {
        self.with_core(|conn| {
            conn.execute(
                "UPDATE lead_threads SET allowed = ?2 WHERE id = ?1",
                params![id, allowed],
            )?;
            get_thread(conn, id)?.ok_or_else(|| invalid("that thread is gone"))
        })
    }

    pub(crate) fn clear_lead_thread(&self, id: &str, up_to_seq: i64) -> Result<StoredThread> {
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let current = get_thread(&tx, id)?.ok_or_else(|| invalid("that thread is gone"))?;
            if current.waiting > 0 {
                return Err(invalid("a thread waiting for you can't be cleared"));
            }
            if current.active_handover || current.working {
                return Err(invalid("a handover in progress can't be cleared"));
            }
            let capped = up_to_seq.clamp(0, current.last_seq);
            tx.execute(
                "UPDATE lead_threads
                 SET cleared_seq = MAX(COALESCE(cleared_seq, 0), ?2)
                 WHERE id = ?1",
                params![id, capped],
            )?;
            tx.commit()?;
            Ok(current)
        })
    }

    pub(crate) fn lead_projects(&self) -> Result<Vec<(String, String, bool)>> {
        self.with(|conn| {
            conn.prepare(
                "SELECT path, name, 1 FROM projects
                 UNION SELECT project_a, removed_a, 0 FROM lead_threads
                        WHERE removed_a IS NOT NULL AND project_a NOT IN (SELECT path FROM projects)
                 UNION SELECT project_b, removed_b, 0 FROM lead_threads
                        WHERE removed_b IS NOT NULL AND project_b NOT IN (SELECT path FROM projects)",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect()
        })
    }

    pub(crate) fn lead_message(&self, id: &str) -> Result<Option<StoredMessage>> {
        self.with(|conn| get(conn, id))
    }

    pub(crate) fn lead_thread(&self, id: &str) -> Result<Option<StoredThread>> {
        self.with(|conn| get_thread(conn, id))
    }

    pub(crate) fn lead_threads(&self, project: &str) -> Result<Vec<StoredThread>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "{THREAD} WHERE ?1 IN (t.project_a, t.project_b) ORDER BY updated DESC"
            ))?;
            stmt.query_map([project], thread)?.collect()
        })
    }

    pub(crate) fn visible_lead_threads(&self, project: &str) -> Result<Vec<StoredThread>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "{THREAD} WHERE ?1 IN (t.project_a, t.project_b)
                 AND (t.cleared_seq IS NULL
                      OR COALESCE((SELECT MAX(m.seq) FROM lead_messages m WHERE m.thread_id = t.id), 0) > t.cleared_seq
                      OR EXISTS(SELECT 1 FROM lead_messages m WHERE m.thread_id = t.id
                                AND (m.state = 'waiting' OR m.handover = 'sent_back')))
                 ORDER BY updated DESC"
            ))?;
            stmt.query_map([project], thread)?.collect()
        })
    }

    pub(crate) fn lead_thread_messages(&self, thread_id: &str) -> Result<Vec<StoredMessage>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {MESSAGE} FROM lead_messages WHERE thread_id = ?1 ORDER BY seq"
            ))?;
            stmt.query_map([thread_id], message)?.collect()
        })
    }

    pub(crate) fn lead_reviews(&self) -> Result<Vec<StoredMessage>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {MESSAGE} FROM lead_messages
                  WHERE state = 'waiting' OR (handover = 'sent_back' AND state != 'declined')
                  ORDER BY seq"
            ))?;
            stmt.query_map([], message)?.collect()
        })
    }

    pub(crate) fn projects_owed_lead_messages(&self) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut stmt = conn
                .prepare("SELECT DISTINCT to_project FROM lead_messages WHERE state = 'sending'")?;
            stmt.query_map([], |row| row.get(0))?.collect()
        })
    }

    pub(crate) fn next_lead_message(&self, project: &str) -> Result<Option<StoredMessage>> {
        self.with(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {MESSAGE} FROM lead_messages
                      WHERE to_project = ?1 AND state = 'sending' ORDER BY send_order LIMIT 1"
                ),
                [project],
                message,
            )
            .optional()
        })
    }

    pub(crate) fn lead_message_lapsed(&self, id: &str, both_bypass: bool) -> Result<bool> {
        self.with(|conn| match sending(conn, id)? {
            Some(message) => Ok(lapsed(conn, &message, both_bypass)?.is_some()),
            None => Ok(true),
        })
    }

    pub(crate) fn hold_uncleared_lead_message(&self, id: &str, both_bypass: bool) -> Result<bool> {
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let Some(message) = sending(&tx, id)? else {
                return Ok(false);
            };
            let why = lapsed(&tx, &message, both_bypass)?;
            if let Some(why) = why {
                tx.execute(
                    "UPDATE lead_messages SET state = 'waiting', review = ?2, cleared_by = NULL,
                            send_order = NULL WHERE id = ?1",
                    params![id, why.as_str()],
                )?;
                forget_held(&tx, id)?;
            }
            tx.commit()?;
            Ok(why.is_some())
        })
    }

    pub(crate) fn lead_message_read(
        &self,
        id: &str,
        by: &str,
        lead_enabled: bool,
    ) -> Result<Option<(String, String, String)>> {
        self.with(|conn| record_lead_message_read(conn, id, by, lead_enabled))
    }

    pub(crate) fn return_lead_message(&self, id: &str, why: &str) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let Some(message) = sending(&tx, id)? else {
                return Ok(());
            };
            tx.execute(
                "UPDATE lead_messages SET state = 'declined', reason = ?2,
                        handover = CASE WHEN handover IS NULL THEN NULL ELSE 'declined' END
                  WHERE id = ?1",
                params![id, why],
            )?;
            forget_held(&tx, id)?;
            if message.kind != LeadMessageKind::Report {
                report(
                    &tx,
                    Report {
                        about: &message,
                        from: &message.to_project,
                        to: &message.from_project,
                        from_session: None,
                        event: LeadEvent::Undelivered,
                        reason: Some(why),
                        text: format!("\"{}\" was not delivered: {why}.", message.name()),
                    },
                )?;
            }
            tx.commit()
        })
    }

    pub(crate) fn note_lead_attended(&self, session_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE lead_pairs SET unattended = 0
                  WHERE EXISTS (SELECT 1 FROM sessions s JOIN workstreams w ON w.id = s.workstream_id
                                 WHERE s.id = ?1 AND s.origin = 'lead'
                                   AND w.project_path IN (project_a, project_b))",
                [session_id],
            )
            .map(|_| ())
        })
    }
}

pub(crate) fn project_labels(projects: &[(String, String)]) -> BTreeMap<String, String> {
    projects
        .iter()
        .map(|(path, name)| {
            let shared = projects.iter().filter(|(_, other)| other == name).count() > 1;
            let folder = std::path::Path::new(path)
                .parent()
                .and_then(|dir| dir.file_name())
                .map(|dir| dir.to_string_lossy().into_owned());
            let label = match folder.filter(|_| shared) {
                Some(folder) => format!("{name} ({folder})"),
                None => name.clone(),
            };
            (path.clone(), label)
        })
        .collect()
}
