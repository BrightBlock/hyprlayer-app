//! opencode's own session store (`<data dir>/opencode.db`), read only for a stopped agent's last reply.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// opencode 2.x's text parts of a session's assistant messages, newest first; the first
/// non-empty one is what its plugin's last `session.text.ended` reported.
const TEXT_PARTS: &str = "SELECT p.data FROM session_part p \
     JOIN session_message m ON m.id = p.message_id \
     WHERE p.session_id = ?1 AND m.type = 'assistant' AND p.type = 'text' \
     ORDER BY m.seq DESC, p.ordinal DESC";

/// `None` when the store, the session or a text part is missing, or the schema is another one.
pub(crate) fn last_reply(data_dir: &Path, session_id: &str) -> Option<String> {
    let path = data_dir.join("opencode.db");
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    let mut stmt = conn.prepare(TEXT_PARTS).ok()?;
    let mut rows = stmt.query([session_id]).ok()?;
    std::iter::from_fn(|| {
        rows.next()
            .ok()
            .flatten()
            .map(|row| row.get::<_, String>(0))
    })
    .filter_map(std::result::Result::ok)
    .find_map(|data| part_text(&data))
}

fn part_text(data: &str) -> Option<String> {
    let part: serde_json::Value = serde_json::from_str(data).ok()?;
    let flagged = |key| part.get(key).and_then(serde_json::Value::as_bool) == Some(true);
    if flagged("synthetic") || flagged("ignored") {
        return None;
    }
    let text = part.get("text")?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}
