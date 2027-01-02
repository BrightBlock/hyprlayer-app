use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::driver::{keyed_transcript, transcript_path};
use crate::contract::Leftover;
use crate::contract::turns::Rewinds;

const INTERRUPT_MARKER: &str = "[Request interrupted by user";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UserRow {
    pub uuid: String,
    pub message_id: String,
    pub parent: Option<String>,
    pub summarized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Start {
    Whole { agrees: bool },
    At(String),
    Fresh,
}

pub(crate) fn user_rows(jsonl: &str) -> Vec<UserRow> {
    jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter_map(|row| user_row(&row, false))
        .collect()
}

// WHY: claude only appends, so what a rewind left behind stays in the file, on another branch.
pub(crate) fn branch(jsonl: &str) -> Vec<UserRow> {
    let rows: Vec<Value> = jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(|row| !flag(row, "isSidechain") && field(row, "uuid").is_some())
        .collect();
    let by_uuid: HashMap<&str, &Value> = rows
        .iter()
        .filter_map(|row| Some((field(row, "uuid")?, row)))
        .collect();
    let mut seen = HashSet::new();
    let mut said = Vec::new();
    let mut summarized = false;
    let mut next = rows.last().and_then(|row| field(row, "uuid"));
    while let Some(row) = next
        .filter(|uuid| seen.insert(*uuid))
        .and_then(|uuid| by_uuid.get(uuid))
    {
        said.extend(user_row(row, summarized).map(|said| UserRow {
            parent: said.parent.filter(|id| by_uuid.contains_key(id.as_str())),
            ..said
        }));
        next = field(row, "parentUuid").or_else(|| {
            let before = field(row, "logicalParentUuid");
            summarized |= before.is_some();
            before
        });
    }
    said.reverse();
    said
}

pub(crate) fn start(branch: &[UserRow], rewinds: &Rewinds) -> Start {
    let gone = |row: &UserRow| rewinds.removed.contains(&row.message_id);
    let first = branch.iter().position(gone);
    if rewinds.any && rewinds.kept.messages == 0 && (first.is_some() || branch.is_empty()) {
        return Start::Fresh;
    }
    let Some(first) = first else {
        return Start::Whole {
            agrees: (1..=rewinds.kept.messages).contains(&branch.len()),
        };
    };
    // WHY: claude cannot resume before its last summary, and a kept row after the cut would go too.
    if branch[first].summarized || !branch[first..].iter().all(gone) {
        return Start::Whole { agrees: false };
    }
    match &branch[first].parent {
        Some(parent) => Start::At(parent.clone()),
        None => Start::Whole { agrees: false },
    }
}

pub(crate) struct Aside(Vec<(PathBuf, PathBuf)>);

impl Aside {
    pub(crate) fn put_back(self) {
        for (file, aside) in self.0 {
            if let Err(e) = std::fs::rename(&aside, &file) {
                tracing::warn!("{} not moved back: {e}", aside.display());
            }
        }
    }
}

pub(crate) fn set_aside(file: &Path, why: &str) -> std::io::Result<PathBuf> {
    let aside = file.with_extension(format!("{}.{why}", uuid::Uuid::new_v4()));
    tracing::info!("{} moved to {}", file.display(), aside.display());
    std::fs::rename(file, &aside)?;
    Ok(aside)
}

// WHY: a worktree that moved leaves a copy under its old folder, which a later launch would find.
pub(crate) fn set_all_aside(
    session_id: &str,
    claude_config_dir: &Path,
    cwd: &Path,
) -> std::io::Result<Aside> {
    let mut moved = Aside(Vec::new());
    while let Some(file) = transcript_path(session_id, Some(claude_config_dir), Some(cwd)) {
        match set_aside(&file, "rewound") {
            Ok(aside) => moved.0.push((file, aside)),
            Err(e) => {
                moved.put_back();
                return Err(e);
            }
        }
    }
    Ok(moved)
}

pub(crate) fn leftover(session_id: &str, claude_config_dir: &Path, cwd: &Path) -> Leftover {
    let Some(file) = transcript_path(session_id, Some(claude_config_dir), Some(cwd)) else {
        return Leftover::None;
    };
    let kept = std::fs::read(&file).unwrap_or_default();
    match user_rows(&String::from_utf8_lossy(&kept)).is_empty() {
        true => Leftover::Unread(file),
        false => Leftover::Read,
    }
}

// WHY: `claude --resume` looks for the transcript under the cwd's project key.
pub(crate) fn relocate_transcript(
    claude_config_dir: &Path,
    session_id: &str,
    cwd: &Path,
) -> std::io::Result<bool> {
    let projects = claude_config_dir.join("projects");
    let dest = keyed_transcript(&projects, cwd, &format!("{session_id}.jsonl"));
    if dest.exists() {
        return Ok(false);
    }
    let Some(source) = transcript_path(session_id, Some(claude_config_dir), None) else {
        return Ok(false);
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(source, &dest)?;
    Ok(true)
}

pub(crate) fn messages_read(
    session_id: &str,
    claude_config_dir: &Path,
    cwd: &Path,
    ids: &[String],
) -> HashSet<String> {
    use std::io::BufRead as _;
    let wanted: HashSet<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| !id.is_empty())
        .collect();
    if wanted.is_empty() {
        return HashSet::new();
    }
    let Some(file) = transcript_path(session_id, Some(claude_config_dir), Some(cwd))
        .and_then(|path| std::fs::File::open(path).ok())
    else {
        return HashSet::new();
    };
    let mut reader = std::io::BufReader::new(file);
    let mut buf = Vec::new();
    let mut found = HashSet::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf);
        if !wanted.iter().any(|id| line.contains(id)) {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = match row.get("type").and_then(Value::as_str) {
            Some("user") => row.get("uuid"),
            Some("attachment") => row.pointer("/attachment/source_uuid"),
            _ => None,
        };
        if let Some(id) = id.and_then(Value::as_str).filter(|id| wanted.contains(id)) {
            found.insert(id.to_string());
            if found.len() == wanted.len() {
                break;
            }
        }
    }
    found
}

fn field<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

fn flag(row: &Value, key: &str) -> bool {
    row.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn user_row(row: &Value, summarized: bool) -> Option<UserRow> {
    if [
        "isMeta",
        "isCompactSummary",
        "isVisibleInTranscriptOnly",
        "isSidechain",
    ]
    .iter()
    .any(|key| flag(row, key))
    {
        return None;
    }
    let human = |origin: Option<&Value>| {
        origin
            .and_then(|origin| field(origin, "kind"))
            .is_none_or(|kind| kind == "human")
    };
    let uuid = field(row, "uuid")?;
    let message_id = match field(row, "type")? {
        "user" => {
            let content = row.get("message").and_then(|m| m.get("content"));
            let first = content.and_then(Value::as_array).and_then(|a| a.first());
            let block = |key| first.and_then(|block| field(block, key));
            let text = content.and_then(Value::as_str).or_else(|| block("text"));
            // WHY: the interrupt marker reaches the app as assistant text, not a user turn.
            let marker = text.is_some_and(|text| text.starts_with(INTERRUPT_MARKER));
            if block("type") == Some("tool_result") || marker || !human(row.get("origin")) {
                return None;
            }
            uuid
        }
        // WHY: a message sent mid-turn joins the turn as an attachment, not a user row.
        "attachment" => {
            let queued = row.get("attachment")?;
            if field(queued, "type") != Some("queued_command")
                || field(queued, "commandMode") != Some("prompt")
                || !human(queued.get("origin"))
            {
                return None;
            }
            field(queued, "source_uuid").unwrap_or(uuid)
        }
        _ => return None,
    };
    Some(UserRow {
        uuid: uuid.to_string(),
        message_id: message_id.to_string(),
        parent: field(row, "parentUuid").map(str::to_string),
        summarized,
    })
}
