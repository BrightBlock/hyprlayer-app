use std::collections::HashMap;
use std::path::{Path, PathBuf};

use memchr::memmem;
use serde::Deserialize;
use serde_json::Value;

use crate::contract::files::recent_jsonl;
use crate::contract::tool_images::{
    Line, LogState, Place, Span, Wanted, data_uri, in_logs, is_id, note_read, only, parts, quoted,
    read_line,
};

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

struct Script {
    call: String,
    only_one_view: bool,
    views: Vec<String>,
}

#[derive(Default)]
struct CodexLog {
    reads: HashMap<String, String>,
    running: Vec<Script>,
}

impl LogState for CodexLog {
    const IMAGE_MARKER: &'static [u8] = br#""input_image""#;

    // WHY: codex's exec scripts name no view for an output image, so only a script that can hold one of each is matched.
    fn on_line(&mut self, line: &Line<'_>, spans: &mut HashMap<String, Vec<Span>>) {
        if line.has(br#""type":"response_item","payload":{"type":"custom_tool_call_output""#) {
            let Some(call) = call_id(line.head) else {
                self.running.clear();
                return;
            };
            let Some(at) = self.running.iter().position(|s| s.call == call) else {
                return;
            };
            let script = self.running.remove(at);
            if let ([view], true, 1) = (&*script.views, script.only_one_view, line.images) {
                let span = line.span(&call, None);
                spans.entry(view.clone()).or_default().push(span);
            }
        } else if line.has(br#""type":"response_item","payload":{"type":"function_call_output""#) {
            let call = call_id(line.head).filter(|_| line.images == 1);
            if let Some((call, read)) = call.and_then(|call| self.reads.remove_entry(&call)) {
                let span = line.span(&call, Some(read));
                spans.entry(call).or_default().push(span);
            }
        } else if line.has(br#""type":"response_item","payload":{"type":"function_call""#) {
            let row = line.whole().unwrap_or_default();
            let arguments = row["payload"]["arguments"].as_str().unwrap_or_default();
            let arguments: Value = serde_json::from_str(arguments).unwrap_or_default();
            if row["payload"]["name"] == "view_image" {
                note_read(
                    &mut self.reads,
                    row["payload"]["call_id"].as_str(),
                    arguments["path"].as_str(),
                );
            }
        } else if line.has(br#""type":"response_item","payload":{"type":"custom_tool_call""#) {
            let Some(call) = call_id(line.head) else {
                return;
            };
            let only_one_view = line.whole().is_some_and(|row| {
                row["payload"]["name"] == "exec"
                    && row["payload"]["input"].as_str().is_some_and(views_once)
            });
            self.running.push(Script {
                call,
                only_one_view,
                views: Vec::new(),
            });
        } else if line.has(br#""item":{"type":"ImageView""#) {
            let view = line
                .whole()
                .filter(|row| row["payload"]["type"] == "item_completed")
                .and_then(|row| row["payload"]["item"]["id"].as_str().map(str::to_string));
            match (&mut *self.running, view) {
                ([script], Some(view)) => script.views.push(view),
                (running, _) => running.iter_mut().for_each(|s| s.only_one_view = false),
            }
        }
    }
}

fn views_once(script: &str) -> bool {
    let count = |needle: &str| script.matches(needle).count();
    count("tools") == 1 && count("tools.view_image(") == 1 && count("load(") == 0
}

fn call_id(head: &[u8]) -> Option<String> {
    const KEY: &[u8] = br#""call_id":""#;
    memmem::find(head, KEY).and_then(|at| quoted(&head[at + KEY.len()..]))
}

fn extract(path: &Path, span: &Span) -> Option<Vec<u8>> {
    let output = read_line::<CodexLine>(path, span)?.payload;
    let images = output.output.into_iter().filter_map(|part| part.image_url);
    (output.call_id == span.call)
        .then(|| only(images))
        .flatten()
        .and_then(|uri| data_uri(&uri))
}

fn codex_item(call: &str) -> (Option<&str>, &str) {
    call.split_once(':')
        .map_or((None, call), |(thread, item)| (Some(thread), item))
}

fn rollout_path(codex_home: &Path, session_id: &str) -> Option<PathBuf> {
    recent_jsonl(&codex_home.join("sessions"), 4, 0.0)
        .into_iter()
        .filter(|(p, _)| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(session_id))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, _)| p)
}

fn logs(wanted: &Wanted) -> Vec<PathBuf> {
    let threads: Vec<&str> = match codex_item(&wanted.call).0 {
        Some(thread) => vec![thread],
        None => wanted.harness_sessions.iter().map(String::as_str).collect(),
    };
    threads
        .into_iter()
        .filter(|thread| is_id(thread))
        .flat_map(|thread| (wanted.roots.iter()).filter_map(move |home| rollout_path(home, thread)))
        .collect()
}

pub(crate) fn find(wanted: &Wanted) -> Vec<Place> {
    let item = codex_item(&wanted.call).1;
    in_logs::<CodexLog>(wanted, logs(wanted), item, extract)
}
