mod extract;
mod scan;

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_models::Harness;
use serde_json::Value;

use super::image_paths;
use super::terminals::{codex_rollout_path, recent_jsonl};
use crate::claude::driver::transcript_path;
use extract::Part;
use scan::{Log, Span};

const SUBAGENT_LOG_DEPTH: usize = 4;
const JUST_WRITTEN: Duration = Duration::from_secs(10);

pub(super) struct ReadCall {
    pub path: String,
    pub nested: bool,
}

pub(super) struct Homes {
    pub claude: PathBuf,
    pub codex: Vec<PathBuf>,
    pub opencode_db: PathBuf,
}

pub(super) struct Wanted {
    pub call: String,
    pub read: ReadCall,
    pub harness: Harness,
    pub harness_sessions: Vec<String>,
    pub cwd: String,
    pub homes: Homes,
}

pub(super) struct Kept(Vec<Place>);

enum Place {
    Line {
        path: PathBuf,
        log: Log,
        span: Span,
    },
    Part {
        db: PathBuf,
        part: Part,
        call: String,
        path: String,
    },
}

#[derive(Default)]
pub(super) struct Found {
    pub kept: Option<Kept>,
    pub just_written: bool,
}

pub(super) fn read_call(event: &Value, call: &str) -> Option<ReadCall> {
    if event["kind"] != "toolUse" || event["id"] != call || event["name"] != "Read" {
        return None;
    }
    let input: Value = serde_json::from_str(event["input"].as_str()?).ok()?;
    let path = input["file_path"].as_str()?;
    image_paths::is_image_path(path).then(|| ReadCall {
        path: path.to_string(),
        nested: event["parentId"].is_string(),
    })
}

impl Kept {
    fn at(places: Vec<Place>) -> Option<Self> {
        (!places.is_empty()).then_some(Self(places))
    }

    pub fn cost(&self) -> u64 {
        self.0.iter().map(Place::cost).sum()
    }

    // WHY: a harness repeats a call's line when it forks or resumes, and some model servers reuse ids, so copies must agree.
    pub fn read(&self) -> Option<Vec<u8>> {
        let mut images = self.0.iter().filter_map(Place::read);
        let first = images.next()?;
        images.all(|image| image == first).then_some(first)
    }
}

impl Place {
    fn cost(&self) -> u64 {
        match self {
            Self::Line { span, .. } => span.len,
            Self::Part { part, .. } => part.len,
        }
    }

    fn read(&self) -> Option<Vec<u8>> {
        match self {
            Self::Line { path, log, span } => {
                let image = extract::from_log(path, *log, span);
                if image.is_none() {
                    scan::forget(path);
                }
                image
            }
            Self::Part {
                db,
                part,
                call,
                path,
            } => extract::from_opencode(db, part, call, path),
        }
    }
}

pub(super) fn find(wanted: &Wanted) -> Found {
    match wanted.harness {
        Harness::Claude => in_logs(claude_logs(wanted), Log::Claude, &wanted.call),
        Harness::Codex => in_logs(codex_logs(wanted), Log::Codex, codex_item(&wanted.call).1),
        Harness::Opencode => in_opencode(wanted),
        Harness::Antigravity => Found::default(),
    }
}

fn in_logs(paths: Vec<PathBuf>, log: Log, call: &str) -> Found {
    let places = paths
        .iter()
        .flat_map(|path| {
            scan::find(path, log, call)
                .inspect_err(|e| tracing::debug!("could not scan {}: {e}", path.display()))
                .unwrap_or_default()
                .into_iter()
                .map(|span| Place::Line {
                    path: path.clone(),
                    log,
                    span,
                })
        })
        .collect();
    Found {
        kept: Kept::at(places),
        just_written: paths.iter().any(|path| just_written(path)),
    }
}

fn just_written(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|at| at.elapsed().map_or(true, |age| age < JUST_WRITTEN))
}

fn claude_logs(wanted: &Wanted) -> Vec<PathBuf> {
    let cwd = Path::new(&wanted.cwd);
    let own = wanted
        .harness_sessions
        .iter()
        .filter_map(|id| transcript_path(id, Some(&wanted.homes.claude), Some(cwd)));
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

// WHY: a codex subagent's item ids are logged as `<thread>:<item>`, and its thread has its own rollout.
fn codex_item(call: &str) -> (Option<&str>, &str) {
    call.split_once(':')
        .map_or((None, call), |(thread, item)| (Some(thread), item))
}

fn codex_logs(wanted: &Wanted) -> Vec<PathBuf> {
    let threads: Vec<&str> = match codex_item(&wanted.call).0 {
        Some(thread) => vec![thread],
        None => wanted.harness_sessions.iter().map(String::as_str).collect(),
    };
    threads
        .into_iter()
        .filter(|thread| is_id(thread))
        .flat_map(|thread| {
            (wanted.homes.codex.iter()).filter_map(move |home| codex_rollout_path(home, thread))
        })
        .collect()
}

fn in_opencode(wanted: &Wanted) -> Found {
    let db = &wanted.homes.opencode_db;
    let places = wanted
        .harness_sessions
        .iter()
        .flat_map(|id| extract::opencode_parts(db, id, &wanted.call, wanted.read.nested))
        .map(|part| Place::Part {
            db: db.clone(),
            part,
            call: wanted.call.clone(),
            path: wanted.read.path.clone(),
        })
        .collect();
    Found {
        kept: Kept::at(places),
        just_written: false,
    }
}

pub(super) fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) fn is_call_id(call: &str) -> bool {
    !call.is_empty() && !call.contains(['"', '\\']) && !call.chars().any(char::is_control)
}
