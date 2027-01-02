use std::io::BufRead;
use std::path::{Path, PathBuf};

use hyprlayer_models::AgentTask;

pub fn brain_transcript_path(home: &Path, conversation_id: &str) -> PathBuf {
    home.join(".gemini")
        .join("antigravity-cli")
        .join("brain")
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

struct ChunkedReader {
    paths: std::vec::IntoIter<PathBuf>,
    current: Option<std::fs::File>,
}

impl ChunkedReader {
    fn open_dir(dir: &Path) -> Option<Self> {
        let mut chunks: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
            })
            .collect();
        if chunks.is_empty() {
            return None;
        }
        chunks.sort_by_key(|a| chunk_sort_key(a));
        Some(Self {
            paths: chunks.into_iter(),
            current: None,
        })
    }
}

fn chunk_sort_key(path: &Path) -> (bool, Option<u64>, String) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let num = path
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<u64>().ok());
    (num.is_none(), num, name)
}

impl std::io::Read for ChunkedReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(file) = self.current.as_mut() {
                let n = file.read(buf)?;
                if n > 0 {
                    return Ok(n);
                }
                self.current = None;
            }
            let Some(next) = self.paths.next() else {
                return Ok(0);
            };
            self.current = Some(std::fs::File::open(next)?);
        }
    }
}

fn open_jsonl_reader(path: &Path) -> Option<Box<dyn std::io::Read>> {
    if path.is_dir() {
        return ChunkedReader::open_dir(path).map(|r| Box::new(r) as Box<dyn std::io::Read>);
    }
    if let Ok(file) = std::fs::File::open(path) {
        return Some(Box::new(file));
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl") {
        let chunks = path.parent()?.join("chunks").join("transcript");
        return ChunkedReader::open_dir(&chunks).map(|r| Box::new(r) as Box<dyn std::io::Read>);
    }
    None
}

fn open_full_transcript_reader(compact_path: &Path) -> Option<Box<dyn std::io::Read>> {
    let dir = compact_path.parent()?;
    [
        dir.join("chunks").join("transcript_full"),
        dir.join("transcript_full"),
        dir.join("transcript_full.jsonl"),
    ]
    .iter()
    .find_map(|p| open_jsonl_reader(p))
}

const TASK_LABEL_CHARS: usize = 80;
const BG_TASK_PREFIX: &str = "Tool is running as a background task with task id:";
const BG_TASK_DESC_PREFIX: &str = "Task Description:";
const SERVER_RESTART_STOPPED: &str = "All your subagents and background tasks have been stopped";

pub fn transcript_stop_state(path: &Path) -> Option<(Option<String>, Vec<AgentTask>)> {
    let reader = open_jsonl_reader(path)?;
    let mut last: Option<(usize, String, bool)> = None;
    let mut pending: Vec<AgentTask> = Vec::new();
    for (idx, line) in std::io::BufReader::new(reader)
        .lines()
        .map_while(Result::ok)
        .enumerate()
    {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let kind = v.get("type").and_then(serde_json::Value::as_str);
        match kind {
            Some("USER_INPUT") => last = None,
            Some("PLANNER_RESPONSE")
                if v.get("source").and_then(serde_json::Value::as_str) == Some("MODEL") =>
            {
                if let Some(content) = v
                    .get("content")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                {
                    let truncated = v
                        .get("truncated_fields")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|arr| arr.iter().any(|f| f.as_str() == Some("content")));
                    last = Some((idx, content.to_string(), truncated));
                }
            }
            Some("GENERIC") => fold_generic_task(&v, &mut pending),
            // WHY: agy wakes itself when a background task ends, starting a turn no one typed.
            Some("SYSTEM_MESSAGE") => {
                last = None;
                fold_system_task(&v, &mut pending);
            }
            _ => {}
        }
    }
    let reply = last.map(|(idx, content, truncated)| {
        if truncated {
            full_transcript_content(path, idx).unwrap_or(content)
        } else {
            content
        }
    });
    Some((reply, pending))
}

pub(crate) fn open_task_ids_from_transcript(path: &Path) -> Vec<String> {
    transcript_stop_state(path)
        .map(|(_, tasks)| tasks.into_iter().map(|t| t.id).collect())
        .unwrap_or_default()
}

fn fold_generic_task(v: &serde_json::Value, pending: &mut Vec<AgentTask>) {
    let Some(content) = v.get("content").and_then(serde_json::Value::as_str) else {
        return;
    };
    match v.get("status").and_then(serde_json::Value::as_str) {
        Some("RUNNING") => {
            let Some(id) = content.lines().find_map(|line| {
                line.trim_start()
                    .strip_prefix(BG_TASK_PREFIX)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            }) else {
                return;
            };
            let label = content
                .lines()
                .find_map(|line| {
                    line.trim_start()
                        .strip_prefix(BG_TASK_DESC_PREFIX)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .map(|s| s.chars().take(TASK_LABEL_CHARS).collect::<String>())
                .unwrap_or_else(|| id.to_string());
            if !pending.iter().any(|t| t.id == id) {
                pending.push(AgentTask {
                    id: id.to_string(),
                    label,
                });
            }
        }
        Some("DONE") => {
            for line in content.lines() {
                if let Some(rest) = line.trim().strip_prefix("Task \"")
                    && let Some((id, tail)) = rest.split_once('"')
                    && matches!(tail.trim(), "cancelled." | "canceled.")
                {
                    pending.retain(|t| t.id != id);
                }
            }
        }
        _ => {}
    }
}

fn fold_system_task(v: &serde_json::Value, pending: &mut Vec<AgentTask>) {
    let Some(content) = v.get("content").and_then(serde_json::Value::as_str) else {
        return;
    };
    if content.contains(SERVER_RESTART_STOPPED) {
        pending.clear();
    }
    let mut rest = content;
    while let Some(at) = rest.find("Task id \"") {
        let after = &rest[at + "Task id \"".len()..];
        let Some((id, tail)) = after.split_once('"') else {
            break;
        };
        let tail_trimmed = tail.trim_start();
        if tail_trimmed.starts_with("finished")
            || tail_trimmed.starts_with("was canceled")
            || tail_trimmed.starts_with("was cancelled")
        {
            pending.retain(|t| t.id != id);
        }
        rest = tail;
    }
}

pub fn latest_reply_from_transcript(path: &Path) -> Option<String> {
    let reader = open_jsonl_reader(path)?;
    let mut last: Option<(usize, String, bool)> = None;
    for (idx, line) in std::io::BufReader::new(reader)
        .lines()
        .map_while(Result::ok)
        .enumerate()
    {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if v.get("type").and_then(serde_json::Value::as_str) == Some("PLANNER_RESPONSE")
            && v.get("source").and_then(serde_json::Value::as_str) == Some("MODEL")
            && let Some(content) = v
                .get("content")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
        {
            let truncated = v
                .get("truncated_fields")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|arr| arr.iter().any(|f| f.as_str() == Some("content")));
            last = Some((idx, content.to_string(), truncated));
        }
    }
    let (idx, content, truncated) = last?;
    if truncated && let Some(full) = full_transcript_content(path, idx) {
        return Some(full);
    }
    Some(content)
}

fn full_transcript_content(compact_path: &Path, line_index: usize) -> Option<String> {
    let reader = open_full_transcript_reader(compact_path)?;
    let line = std::io::BufReader::new(reader)
        .lines()
        .nth(line_index)?
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(&line).ok()?;
    v.get("content")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
}
