use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::marker::PhantomData;
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, params};
use serde::de::{DeserializeOwned, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use super::scan::{Log, Span};

const BUSY: Duration = Duration::from_millis(200);

#[derive(Deserialize)]
struct ClaudeLine {
    message: ClaudeMessage,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    #[serde(deserialize_with = "parts")]
    content: Vec<ClaudeResult>,
}

#[derive(Deserialize)]
struct ClaudeResult {
    #[serde(default)]
    tool_use_id: String,
    #[serde(default, deserialize_with = "parts")]
    content: Vec<ClaudePart>,
}

#[derive(Deserialize)]
struct ClaudePart {
    source: Option<ClaudeSource>,
}

#[derive(Deserialize)]
struct ClaudeSource {
    data: Option<String>,
}

#[derive(Deserialize)]
struct CodexLine {
    payload: CodexOutput,
}

#[derive(Deserialize)]
struct CodexOutput {
    call_id: String,
    #[serde(deserialize_with = "parts")]
    output: Vec<CodexPart>,
}

#[derive(Deserialize)]
struct CodexPart {
    image_url: Option<String>,
}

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

fn parts<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    struct Parts<T>(PhantomData<T>);
    impl<'de, T: DeserializeOwned> Visitor<'de> for Parts<T> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("text or a list of parts")
        }

        fn visit_str<E>(self, _: &str) -> Result<Vec<T>, E> {
            Ok(Vec::new())
        }

        fn visit_unit<E>(self) -> Result<Vec<T>, E> {
            Ok(Vec::new())
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Vec<T>, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(Vec::new())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            std::iter::from_fn(|| seq.next_element().transpose()).collect()
        }
    }
    d.deserialize_any(Parts(PhantomData))
}

fn only<T>(items: impl IntoIterator<Item = T>) -> Option<T> {
    let mut items = items.into_iter();
    items.next().filter(|_| items.next().is_none())
}

fn data_uri(uri: &str) -> Option<Vec<u8>> {
    let (head, data) = uri.split_once(";base64,")?;
    head.starts_with("data:image/")
        .then(|| B64.decode(data).ok())
        .flatten()
}

fn line<T: DeserializeOwned>(path: &Path, span: &Span) -> Option<T> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(span.at)).ok()?;
    serde_json::from_reader(BufReader::new(file.take(span.len))).ok()
}

pub(super) fn from_log(path: &Path, log: Log, span: &Span) -> Option<Vec<u8>> {
    match log {
        Log::Claude => {
            let row: ClaudeLine = line(path, span)?;
            let results = row.message.content.into_iter();
            let result = only(results.filter(|result| result.tool_use_id == span.call))?;
            let source = only(result.content.into_iter().filter_map(|part| part.source))?;
            B64.decode(source.data?).ok()
        }
        Log::Codex => {
            let output = line::<CodexLine>(path, span)?.payload;
            let images = output.output.into_iter().filter_map(|part| part.image_url);
            (output.call_id == span.call)
                .then(|| only(images))
                .flatten()
                .and_then(|uri| data_uri(&uri))
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Part {
    message: String,
    ordinal: i64,
    pub len: u64,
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

pub(super) fn opencode_parts(db: &Path, session: &str, call: &str, nested: bool) -> Vec<Part> {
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

pub(super) fn from_opencode(db: &Path, part: &Part, call: &str, path: &str) -> Option<Vec<u8>> {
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
