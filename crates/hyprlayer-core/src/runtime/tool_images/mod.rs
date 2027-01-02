mod extract;
mod scan;

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_models::Harness;
use serde_json::Value;

use super::image_paths;
use crate::agent::{TerminalPaths, support};
use crate::claude::driver::transcript_path;
use crate::contract::files::recent_jsonl;
use extract::Part;
use scan::{Log, Span};

const SUBAGENT_LOG_DEPTH: usize = 4;
const LATE: Duration = Duration::from_secs(1);

pub(super) struct ReadCall {
    pub path: String,
    pub nested: bool,
    pub landed: Option<f64>,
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

impl Wanted {
    // WHY: a harness reports a tool's result shortly before its own log has the line.
    pub fn line_due_within(&self, now: f64) -> Duration {
        match self.harness {
            Harness::Antigravity => Duration::ZERO,
            Harness::Claude | Harness::Codex | Harness::Opencode => {
                let age = self.read.landed.map_or(0., |landed| (now - landed).max(0.));
                LATE.saturating_sub(Duration::from_secs_f64(age / 1000.))
            }
        }
    }

    fn names(&self, recorded: &str) -> bool {
        Path::new(&self.cwd).join(recorded) == Path::new(&self.read.path)
            || recorded == self.read.path
    }
}

pub(super) fn is_result(event: &Value, call: &str) -> bool {
    event["kind"] == "toolResult" && event["toolUseId"] == call
}

pub(super) fn read_call(event: &Value, call: &str, asked: Option<&str>) -> Option<ReadCall> {
    if event["kind"] != "toolUse" || event["id"] != call || event["name"] != "Read" {
        return None;
    }
    let input: Value = serde_json::from_str(event["input"].as_str()?).ok()?;
    let path = input["file_path"].as_str()?;
    let wanted = image_paths::is_image_path(path) && asked.is_none_or(|asked| asked == path);
    wanted.then(|| ReadCall {
        path: path.to_string(),
        nested: event["parentId"].is_string(),
        landed: None,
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

pub(super) fn find(wanted: &Wanted) -> Option<Kept> {
    Kept::at(match wanted.harness {
        Harness::Claude => in_logs(wanted, claude_logs(wanted), Log::Claude, &wanted.call),
        Harness::Codex => {
            let item = codex_item(&wanted.call).1;
            in_logs(wanted, codex_logs(wanted), Log::Codex, item)
        }
        Harness::Opencode => in_opencode(wanted),
        Harness::Antigravity => Vec::new(),
    })
}

fn in_logs(wanted: &Wanted, paths: Vec<PathBuf>, log: Log, call: &str) -> Vec<Place> {
    paths
        .iter()
        .flat_map(|path| {
            scan::find(path, log, call)
                .inspect_err(|e| tracing::debug!("could not scan {}: {e}", path.display()))
                .unwrap_or_default()
                .into_iter()
                .filter(|span| span.read.as_deref().is_none_or(|read| wanted.names(read)))
                .map(|span| Place::Line {
                    path: path.clone(),
                    log,
                    span,
                })
        })
        .collect()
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
            (wanted.homes.codex.iter()).filter_map(move |home| {
                let paths = TerminalPaths {
                    home: Path::new(""),
                    claude_config_dir: Path::new(""),
                    codex_home: home,
                    worktree: None,
                };
                (support(Harness::Codex).terminal.session_path)(&paths, thread)
            })
        })
        .collect()
}

fn in_opencode(wanted: &Wanted) -> Vec<Place> {
    let db = &wanted.homes.opencode_db;
    wanted
        .harness_sessions
        .iter()
        .flat_map(|id| extract::opencode_parts(db, id, &wanted.call, wanted.read.nested))
        .map(|part| Place::Part {
            db: db.clone(),
            part,
            call: wanted.call.clone(),
            path: wanted.read.path.clone(),
        })
        .collect()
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
