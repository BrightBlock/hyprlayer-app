use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, params};
use serde::Deserialize;

use crate::contract::tool_images::{Place, Wanted, data_uri, only, parts};

const BUSY: Duration = Duration::from_millis(200);

#[derive(Deserialize)]
struct OpenCodeTool {
    id: String,
    name: String,
    state: OpenCodeState,
}

#[derive(Deserialize)]
struct OpenCodeState {
    input: OpenCodeInput,
    #[serde(default, deserialize_with = "parts")]
    content: Vec<OpenCodePart>,
}

#[derive(Deserialize)]
struct OpenCodeInput {
    path: String,
}

#[derive(Deserialize)]
struct OpenCodePart {
    uri: Option<String>,
}

#[derive(Debug, Clone)]
struct Part {
    message: String,
    ordinal: i64,
    len: u64,
}

fn read_only(db: &Path) -> Option<Connection> {
    if !db.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db, flags).ok()?;
    conn.busy_timeout(BUSY).ok()?;
    Some(conn)
}

fn opencode_parts(db: &Path, session: &str, call: &str, nested: bool) -> Vec<Part> {
    read_only(db)
        .and_then(|conn| parts_of(&conn, session, call, nested).ok())
        .unwrap_or_default()
}

fn parts_of(
    conn: &Connection,
    session: &str,
    call: &str,
    nested: bool,
) -> rusqlite::Result<Vec<Part>> {
    let sessions = match nested {
        false => "SELECT ?1",
        true => {
            "WITH RECURSIVE under(id) AS (
                 SELECT id FROM session_v2 WHERE parent_id = ?1
                 UNION SELECT s.id FROM session_v2 s JOIN under ON s.parent_id = under.id
             ) SELECT id FROM under"
        }
    };
    conn.prepare(&format!(
        "SELECT message_id, ordinal, octet_length(data) FROM session_part
         WHERE session_id IN ({sessions}) AND type = 'tool' AND call_id = ?2"
    ))?
    .query_map(params![session, call], |row| {
        Ok(Part {
            message: row.get(0)?,
            ordinal: row.get(1)?,
            len: row.get::<_, i64>(2)?.max(0) as u64,
        })
    })?
    .collect()
}

fn from_opencode(db: &Path, part: &Part, call: &str, path: &str) -> Option<Vec<u8>> {
    let conn = read_only(db)?;
    let data: String = conn
        .query_row(
            "SELECT data FROM session_part
             WHERE message_id = ?1 AND ordinal = ?2 AND octet_length(data) <= ?3",
            params![part.message, part.ordinal, part.len as i64],
            |row| row.get(0),
        )
        .optional()
        .ok()??;
    let tool: OpenCodeTool = serde_json::from_str(&data).ok()?;
    drop(data);
    if tool.id != call || tool.name != "read" || tool.state.input.path != path {
        return None;
    }
    only(tool.state.content.into_iter().filter_map(|part| part.uri)).and_then(|uri| data_uri(&uri))
}

pub(crate) fn find(wanted: &Wanted) -> Vec<Place> {
    let Some(db) = wanted.roots.first() else {
        return Vec::new();
    };
    wanted
        .harness_sessions
        .iter()
        .flat_map(|id| opencode_parts(db, id, &wanted.call, wanted.read.nested))
        .map(|part| {
            let (db, call, path) = (db.clone(), wanted.call.clone(), wanted.read.path.clone());
            Place::new(part.len, move || from_opencode(&db, &part, &call, &path))
        })
        .collect()
}
