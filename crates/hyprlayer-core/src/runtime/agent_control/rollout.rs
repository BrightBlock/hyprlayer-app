//! A codex rollout read forward from where the last read stopped: the effort, plan mode, token
//! counts and `update_plan` task list its hooks never carry.

use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use hyprlayer_models::{PtyAgentContext, PtyAgentStatus, TaskProgress};
use memchr::memmem;
use serde::Deserialize;
use serde_json::Value;

use super::js_literal;
use crate::codex::protocol::plan_events;
use crate::task_list::EventFold;

/// Only these records are parsed; every other line is skipped unread.
const MARKERS: [&[u8]; 4] = [
    b"\"turn_context\"",
    b"\"thread_settings_applied\"",
    b"\"token_count\"",
    b"update_plan",
];
/// How a code-mode `exec` script calls the plan tool; its argument is a JavaScript literal.
const PLAN_CALL: &str = "tools.update_plan(";

/// One agent's read position; a new path (a resumed or cleared session) starts from the top.
#[derive(Default)]
pub(crate) struct RolloutTail {
    path: Option<PathBuf>,
    offset: u64,
    /// The task list its `update_plan` calls keep, folded as a composer session's plan updates.
    list: EventFold,
    /// The progress the last read handed out, so a reset whose next open fails still reports.
    reported: Option<TaskProgress>,
}

/// What the lines since the last read reported; `None` leaves that field as it was.
#[derive(Default)]
pub(crate) struct RolloutDelta {
    model: Option<String>,
    effort: Option<String>,
    planning: Option<bool>,
    context: Option<Option<PtyAgentContext>>,
    /// The task list's progress when this read changed it; `Some(None)` when it emptied.
    pub(crate) tasks: Option<Option<TaskProgress>>,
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

    fn fold(&mut self, record: Record, list: &mut EventFold) {
        let payload = record.payload;
        let mut settings = |model: Option<String>, effort: Option<String>, mode: Option<Mode>| {
            self.model = model.or(self.model.take());
            self.effort = effort.or(self.effort.take());
            if let Some(mode) = mode.and_then(|m| m.mode) {
                self.planning = Some(mode == "plan");
            }
        };
        match (record.kind.as_str(), payload.kind.as_deref()) {
            ("turn_context", _) => {
                settings(payload.model, payload.effort, payload.collaboration_mode)
            }
            ("event_msg", Some("thread_settings_applied")) => {
                if let Some(t) = payload.thread_settings {
                    settings(t.model, t.reasoning_effort, t.collaboration_mode);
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
            ("response_item", Some("function_call" | "custom_tool_call")) => {
                plans(&payload)
                    .iter()
                    .flat_map(plan_events)
                    .for_each(|event| {
                        list.apply(&event);
                    });
            }
            _ => {}
        }
    }
}

/// The plans a tool call sets: an `update_plan` call's arguments, or each `tools.update_plan(…)`
/// in a code-mode script.
fn plans(payload: &Payload) -> Vec<Value> {
    let text = |v: &Option<Value>| v.as_ref().and_then(Value::as_str).map(str::to_string);
    match payload.kind.as_deref() {
        Some("function_call") if text(&payload.name).as_deref() == Some("update_plan") => {
            text(&payload.arguments)
                .and_then(|args| serde_json::from_str(&args).ok())
                .into_iter()
                .collect()
        }
        // Only code mode's script runs the plan tool: an `apply_patch` may carry the same text.
        Some("custom_tool_call") if text(&payload.name).as_deref() == Some("exec") => {
            text(&payload.input)
                .map(|script| {
                    script
                        .match_indices(PLAN_CALL)
                        .filter_map(|(at, _)| {
                            js_literal::parse(&script, &script[at + PLAN_CALL.len()..])
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

impl RolloutTail {
    /// Reads whole lines past the last read; a half-written last line waits for the next call.
    pub(crate) fn read(&mut self, path: &Path) -> std::io::Result<RolloutDelta> {
        if self.path.as_deref() != Some(path) {
            self.path = Some(path.to_path_buf());
            self.restart();
        }
        let mut file = std::fs::File::open(path)?;
        // Rewritten shorter, the offset would sit past its end for good.
        if file.metadata()?.len() < self.offset {
            self.restart();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut delta = RolloutDelta::default();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                break;
            }
            self.offset += n as u64;
            if !MARKERS.iter().any(|m| memmem::find(&line, m).is_some()) {
                continue;
            }
            if let Ok(record) = serde_json::from_slice::<Record>(&line) {
                delta.fold(record, &mut self.list);
            }
        }
        let progress = self.list.tasks().progress();
        if progress != self.reported {
            self.reported.clone_from(&progress);
            delta.tasks = Some(progress);
        }
        Ok(delta)
    }

    fn restart(&mut self) {
        self.offset = 0;
        self.list = EventFold::default();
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
    thread_settings: Option<ThreadSettings>,
    info: Option<TokenInfo>,
    /// A tool call's; loose, since other records reuse the names with other shapes.
    name: Option<Value>,
    arguments: Option<Value>,
    input: Option<Value>,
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

#[cfg(test)]
mod tests {
    use super::*;

    const UPDATE_PLAN: &str =
        include_str!("../../../tests/fixtures/pty_tasks/codex_update_plan.jsonl");
    const UPDATE_PLAN_EXEC: &str =
        include_str!("../../../tests/fixtures/pty_tasks/codex_update_plan_exec.jsonl");
    const UPDATE_PLAN_JS: &str =
        include_str!("../../../tests/fixtures/pty_tasks/codex_update_plan_js.jsonl");

    fn append(path: &Path, body: &str) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    }

    fn progress(delta: &RolloutDelta) -> Option<Option<(u32, u32, Option<String>)>> {
        (delta.tasks.clone()).map(|p| p.map(|p| (p.done, p.total, p.active)))
    }

    #[test]
    fn update_plan_calls_fill_the_task_list_as_the_rollout_grows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        append(&path, UPDATE_PLAN);
        let mut tail = RolloutTail::default();
        let first = tail.read(&path).unwrap();
        assert_eq!(
            progress(&first),
            Some(Some((0, 3, Some("Read the code".into())))),
            "the tool's description in the instructions is no call"
        );
        let mut status = PtyAgentStatus::default();
        first.apply(&mut status);
        assert_eq!(status.context.map(|c| c.tokens), Some(20_000));

        let mut exec = UPDATE_PLAN_EXEC.lines();
        append(&path, &format!("{}\n", exec.next().unwrap()));
        assert_eq!(
            progress(&tail.read(&path).unwrap()),
            Some(Some((2, 3, Some("Run the tests".into())))),
            "a code-mode script's call counts too"
        );
        append(&path, &format!("{}\n", exec.next().unwrap()));
        assert_eq!(progress(&tail.read(&path).unwrap()), None, "no new plan");
        append(&path, &format!("{}\n", exec.next().unwrap()));
        assert_eq!(
            progress(&tail.read(&path).unwrap()),
            Some(Some((3, 3, None)))
        );
    }

    #[test]
    fn a_rollout_without_a_plan_reports_no_tasks_and_a_new_one_clears_them() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.jsonl");
        append(&plain, UPDATE_PLAN.lines().last().unwrap());
        append(&plain, "\n");
        let mut tail = RolloutTail::default();
        assert_eq!(progress(&tail.read(&plain).unwrap()), None);

        let planned = dir.path().join("planned.jsonl");
        append(&planned, UPDATE_PLAN);
        assert!(progress(&tail.read(&planned).unwrap()).is_some());
        assert_eq!(
            progress(&tail.read(&plain).unwrap()),
            Some(None),
            "a resumed or cleared session starts its list over"
        );
    }

    /// Real code-mode calls, trimmed: codex writes no resolved plan, only the script, and most
    /// pass a JavaScript literal, not JSON.
    #[test]
    fn code_mode_plans_written_as_javascript_literals_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let mut tail = RolloutTail::default();
        let seen: Vec<_> = UPDATE_PLAN_JS
            .lines()
            .step_by(2)
            .map(|line| {
                append(&path, &format!("{line}\n"));
                progress(&tail.read(&path).unwrap())
            })
            .collect();
        assert_eq!(
            seen,
            [
                Some(Some((0, 4, Some("Inspect the design tokens".into())))),
                Some(Some((1, 5, Some("Remove redundant comments".into())))),
                Some(Some((4, 5, Some("Run the checks".into())))),
                Some(Some((
                    1,
                    3,
                    Some("Make the runtime harness-neutral".into())
                ))),
                Some(Some((2, 2, None))),
            ],
            "unquoted keys, a const it names, Promise.all, and lenient quotes and commas"
        );
    }

    #[test]
    fn only_an_exec_script_sets_the_plan() {
        let script = r#"await tools.update_plan({"plan":[{"step":"a","status":"completed"}]});"#;
        let line = |name: &str| {
            serde_json::json!({
                "type": "response_item",
                "payload": { "type": "custom_tool_call", "name": name, "input": script },
            })
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        append(&path, &format!("{}\n", line("apply_patch")));
        let mut tail = RolloutTail::default();
        assert_eq!(
            progress(&tail.read(&path).unwrap()),
            None,
            "a patch that mentions the plan tool sets no plan"
        );
        append(&path, &format!("{}\n", line("exec")));
        assert_eq!(
            progress(&tail.read(&path).unwrap()),
            Some(Some((1, 1, None)))
        );
    }

    #[test]
    fn a_script_with_two_plan_calls_keeps_the_last_and_a_malformed_one_is_skipped() {
        let script = r#"await tools.update_plan({"plan":[{"step":"a","status":"in_progress"}]}); await tools.update_plan({plan: oops}); await tools.update_plan({"plan":[{"step":"a","status":"completed"},{"step":"b","status":"pending"}]});"#;
        let line = serde_json::json!({
            "type": "response_item",
            "payload": { "type": "custom_tool_call", "name": "exec", "input": script },
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        append(&path, &format!("{line}\n"));
        assert_eq!(
            progress(&RolloutTail::default().read(&path).unwrap()),
            Some(Some((1, 2, None)))
        );
    }
}
