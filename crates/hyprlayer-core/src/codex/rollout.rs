//! A codex rollout read forward from where the last read stopped: the effort, plan mode and token
//! counts its hooks never carry.

use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use hyprlayer_models::{PtyAgentContext, PtyAgentStatus};
use memchr::memmem;
use serde::Deserialize;

/// Only these records are parsed; every other line is skipped unread.
const MARKERS: [&[u8]; 3] = [
    b"\"turn_context\"",
    b"\"thread_settings_applied\"",
    b"\"token_count\"",
];

/// One agent's read position; a new path (a resumed or cleared session) starts from the top.
#[derive(Default)]
pub(crate) struct RolloutTail {
    path: Option<PathBuf>,
    offset: u64,
}

/// What the lines since the last read reported; `None` leaves that field as it was.
#[derive(Default)]
pub(crate) struct RolloutDelta {
    model: Option<String>,
    effort: Option<String>,
    planning: Option<bool>,
    context: Option<Option<PtyAgentContext>>,
    pub(crate) approvals_reviewer: Option<String>,
}

impl RolloutDelta {
    pub(crate) fn apply(self, status: &mut PtyAgentStatus) {
        if let Some(model) = self.model {
            status.model = Some(model);
        }
        if let Some(effort) = self.effort {
            status.effort = Some(effort);
        }
        if let Some(planning) = self.planning {
            status.planning = planning;
        }
        if let Some(context) = self.context {
            status.context = context;
        }
    }

    fn fold(&mut self, record: Record) {
        let payload = record.payload;
        let mut settings = |model: Option<String>,
                            effort: Option<String>,
                            mode: Option<Mode>,
                            reviewer: Option<String>| {
            self.model = model.or(self.model.take());
            self.effort = effort.or(self.effort.take());
            if let Some(mode) = mode.and_then(|m| m.mode) {
                self.planning = Some(mode == "plan");
            }
            self.approvals_reviewer = reviewer.or(self.approvals_reviewer.take());
        };
        match (record.kind.as_str(), payload.kind.as_deref()) {
            ("turn_context", _) => settings(
                payload.model,
                payload.effort,
                payload.collaboration_mode,
                payload.approvals_reviewer,
            ),
            ("event_msg", Some("thread_settings_applied")) => {
                if let Some(t) = payload.thread_settings {
                    settings(
                        t.model,
                        t.reasoning_effort,
                        t.collaboration_mode,
                        t.approvals_reviewer,
                    );
                }
            }
            // A null `info` means codex has nothing to show yet.
            ("event_msg", Some("token_count")) => {
                self.context = Some(payload.info.and_then(|info| {
                    let tokens = info.last_token_usage?.total_tokens;
                    let window = info.model_context_window?;
                    Some(PtyAgentContext {
                        tokens,
                        window,
                        percent: Some(codex_used_percent(tokens, window)),
                    })
                }));
            }
            _ => {}
        }
    }
}

impl RolloutTail {
    /// Reads whole lines past the last read; a half-written last line waits for the next call.
    pub(crate) fn read(&mut self, path: &Path) -> std::io::Result<RolloutDelta> {
        if self.path.as_deref() != Some(path) {
            self.path = Some(path.to_path_buf());
            self.offset = 0;
        }
        let mut file = std::fs::File::open(path)?;
        // Rewritten shorter, the offset would sit past its end for good.
        if file.metadata()?.len() < self.offset {
            self.offset = 0;
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut delta = RolloutDelta::default();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                return Ok(delta);
            }
            self.offset += n as u64;
            if !MARKERS.iter().any(|m| memmem::find(&line, m).is_some()) {
                continue;
            }
            if let Ok(record) = serde_json::from_slice::<Record>(&line) {
                delta.fold(record);
            }
        }
    }
}

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    payload: Payload,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    collaboration_mode: Option<Mode>,
    approvals_reviewer: Option<String>,
    thread_settings: Option<ThreadSettings>,
    info: Option<TokenInfo>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Mode {
    mode: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ThreadSettings {
    model: Option<String>,
    reasoning_effort: Option<String>,
    collaboration_mode: Option<Mode>,
    approvals_reviewer: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TokenInfo {
    last_token_usage: Option<TokenUsage>,
    model_context_window: Option<u32>,
}

#[derive(Deserialize)]
struct TokenUsage {
    total_tokens: u32,
}

/// codex's own "% context left" (`TokenUsage::percent_of_context_window_remaining`), as used:
/// it sets aside a fixed baseline for the system prompt, so raw used/window never matches its footer.
pub(crate) fn codex_used_percent(tokens: u32, window: u32) -> u32 {
    const BASELINE: f64 = 12_000.0;
    let window = f64::from(window);
    if window <= BASELINE {
        return 100;
    }
    let effective = window - BASELINE;
    let used = (f64::from(tokens) - BASELINE).max(0.0);
    let left = ((effective - used).max(0.0) / effective * 100.0).round();
    100 - left as u32
}

/// The last reply a codex rollout holds: a finished turn's `task_complete.last_agent_message`
/// (what codex's `Stop` hook reports), or the last assistant message of a turn cut short.
pub(crate) fn last_reply(path: &Path) -> Option<String> {
    let mut reader = BufReader::new(std::fs::File::open(path).ok()?);
    let mut line = Vec::new();
    let mut last = None;
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        let reply = [&b"\"task_complete\""[..], b"\"assistant\""]
            .iter()
            .any(|m| memmem::find(&line, m).is_some())
            .then(|| serde_json::from_slice::<ReplyRecord>(&line).ok())
            .flatten()
            .and_then(ReplyRecord::reply);
        last = reply.or(last);
        line.clear();
    }
    last
}

#[derive(Deserialize)]
struct ReplyRecord {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    payload: ReplyPayload,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReplyPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    content: Vec<ContentItem>,
    last_agent_message: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ContentItem {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

impl ReplyRecord {
    fn reply(self) -> Option<String> {
        let p = self.payload;
        let text = match (self.kind.as_str(), p.kind.as_deref(), p.role.as_deref()) {
            ("event_msg", Some("task_complete"), _) => p.last_agent_message?,
            ("response_item", Some("message"), Some("assistant")) => p
                .content
                .into_iter()
                .filter(|c| c.kind.as_deref() == Some("output_text"))
                .filter_map(|c| c.text)
                .collect::<Vec<_>>()
                .join("\n"),
            _ => return None,
        };
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}
