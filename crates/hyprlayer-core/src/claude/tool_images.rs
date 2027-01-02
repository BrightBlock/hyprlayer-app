use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use memchr::memmem;
use serde::Deserialize;

use super::driver::transcript_path;
use crate::contract::files::recent_jsonl;
use crate::contract::tool_images::{
    Line, LogState, Place, Span, Wanted, in_logs, note_read, only, parts, quoted, read_line,
};

const SUBAGENT_LOG_DEPTH: usize = 4;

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

#[derive(Default)]
struct ClaudeLog {
    reads: HashMap<String, String>,
}

impl LogState for ClaudeLog {
    const IMAGE_MARKER: &'static [u8] = br#""type":"image""#;

    fn on_line(&mut self, line: &Line<'_>, spans: &mut HashMap<String, Vec<Span>>) {
        if line.has(br#""type":"tool_use""#) && line.has(br#""name":"Read""#) {
            let row = line.whole().unwrap_or_default();
            for call in row["message"]["content"].as_array().into_iter().flatten() {
                note_read(
                    &mut self.reads,
                    call["id"].as_str(),
                    call["input"]["file_path"].as_str(),
                );
            }
        }
        if line.images == 0 {
            return;
        }
        const KEY: &[u8] = br#""tool_use_id":""#;
        let ids: Vec<String> = memmem::find_iter(line.head, KEY)
            .filter_map(|at| quoted(&line.head[at + KEY.len()..]))
            .collect();
        for id in ids {
            if let Some(read) = self.reads.get(&id) {
                let span = line.span(&id, Some(read.clone()));
                spans.entry(id).or_default().push(span);
            }
        }
    }
}

fn extract(path: &Path, span: &Span) -> Option<Vec<u8>> {
    let row: ClaudeLine = read_line(path, span)?;
    let results = row.message.content.into_iter();
    let result = only(results.filter(|result| result.tool_use_id == span.call))?;
    let source = only(result.content.into_iter().filter_map(|part| part.source))?;
    B64.decode(source.data?).ok()
}

fn logs(wanted: &Wanted) -> Vec<PathBuf> {
    let Some(config_dir) = wanted.roots.first() else {
        return Vec::new();
    };
    let cwd = Path::new(&wanted.cwd);
    let own = wanted
        .harness_sessions
        .iter()
        .filter_map(|id| transcript_path(id, Some(config_dir), Some(cwd)));
    if !wanted.read.nested {
        return own.collect();
    }
    own.flat_map(|log| {
        let subagents = log.with_extension("").join("subagents");
        recent_jsonl(&subagents, SUBAGENT_LOG_DEPTH, 0.0)
    })
    .map(|(path, _)| path)
    .collect()
}

pub(crate) fn find(wanted: &Wanted) -> Vec<Place> {
    in_logs::<ClaudeLog>(wanted, logs(wanted), &wanted.call, extract)
}
