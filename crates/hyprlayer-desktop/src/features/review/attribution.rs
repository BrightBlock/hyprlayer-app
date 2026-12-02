//! `attribution.ts`: the plan task each changed file was edited under, read from the implement
//! session's tracked tasks and its edits.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use hyprlayer_client::session::transcript::{ItemKind, ToolResult, TranscriptItem};
use regex::Regex;
use serde_json::Value;

use crate::features::plan::doc::{Phase, RowKind};
use crate::features::session::tasks::{self, Status, Tracked};
use crate::features::session::tools;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRef {
    pub phase: Option<String>,
    pub task: Option<String>,
    pub subject: String,
}

#[derive(Default)]
pub struct Attribution {
    by_file: HashMap<String, Vec<TaskRef>>,
    /// The session tracked tasks at all; the file tree offers by-task grouping only then.
    pub tracked: bool,
}

const TRACKING: [&str; 4] = ["TaskCreate", "TaskUpdate", "TaskList", "TodoWrite"];
const EDITS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];

static TASK_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*\[P(\d+[a-z]?)\.(\d+)\]\s*").expect("a valid pattern"));
static ID_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*\[P\d+[a-z]?(?:\.\d+)?\]\s*").expect("a valid pattern"));
static PHASE_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*\[P(\d+[a-z]?)(\.\d+)?\]").expect("a valid pattern"));
static PHASE_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*phase\s+(\d+[a-z]?)\b").expect("a valid pattern"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("a valid pattern"));

enum Parsed {
    Track,
    Edit(Vec<String>),
}

fn is_subagent_todo(name: &str, parent: Option<&str>) -> bool {
    name == "TodoWrite" && parent.is_some()
}

fn parse(
    name: &str,
    input: &str,
    result: Option<&ToolResult>,
    parent: Option<&str>,
) -> Option<Parsed> {
    if TRACKING.contains(&name) {
        return (!is_subagent_todo(name, parent)).then_some(Parsed::Track);
    }
    if !EDITS.contains(&name) || result.is_none_or(|r| r.is_error) {
        return None;
    }
    // A Codex patch carries one entry per file.
    let edits: Vec<String> = match name {
        "MultiEdit" => serde_json::from_str::<Value>(input)
            .ok()
            .and_then(|v| v.get("edits").and_then(Value::as_array).cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|e| e.get("file_path").and_then(Value::as_str))
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    let paths = tools::file_path(name, input).into_iter().chain(edits).fold(
        Vec::new(),
        |mut seen: Vec<String>, p| {
            if !seen.contains(&p) {
                seen.push(p);
            }
            seen
        },
    );
    (!paths.is_empty()).then_some(Parsed::Edit(paths))
}

fn relative_to(root: &str, path: &str) -> Option<String> {
    let base = root.replace('\\', "/");
    let base = base.trim_end_matches('/');
    let p = path.replace('\\', "/");
    let bytes = p.as_bytes();
    let drive = bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/";
    let rel = match p.strip_prefix(&format!("{base}/")) {
        Some(rel) => rel.to_string(),
        None if p.starts_with('/') || drive => return None,
        None => {
            let mut rel = p.as_str();
            while let Some(rest) = rel.strip_prefix("./") {
                rel = rest;
            }
            rel.to_string()
        }
    };
    (!rel.is_empty() && !rel.split('/').any(|s| s == "..")).then_some(rel)
}

fn same_ref(a: &TaskRef, b: &TaskRef) -> bool {
    a.phase == b.phase && a.task == b.task && (a.phase.is_some() || a.subject == b.subject)
}

fn normalize(text: &str) -> String {
    let stripped = ID_TAG
        .replace(text, "")
        .replace(['`'], "")
        .replace("**", "");
    let lowered = SPACES
        .replace_all(&stripped.to_lowercase(), " ")
        .trim()
        .to_string();
    lowered
        .trim_end_matches(['.', ':', ';', ',', '!'])
        .trim()
        .to_string()
}

/// `todoPhaseLabel`: `Phase 2: …` or a `[P2]` tag; `[P2.3]` names a task instead.
fn todo_phase_label(subject: &str) -> Option<String> {
    match PHASE_TAG.captures(subject) {
        Some(tag) => tag.get(2).is_none().then(|| tag[1].to_string()),
        None => PHASE_WORD.captures(subject).map(|c| c[1].to_string()),
    }
}

/// `matchTodoToPlan` with nothing taken: the phase and the row a todo names; `None` row is phase-level.
fn match_todo(phases: &[Phase], subject: &str) -> Option<(String, Option<String>)> {
    let by_label = |label: &str| phases.iter().find(|p| p.label.eq_ignore_ascii_case(label));
    let tagged = TASK_TAG.captures(subject).and_then(|tag| {
        let phase = by_label(&tag[1])?;
        let want = format!("p{}.{}", &tag[1], &tag[2]);
        let row = phase
            .rows
            .iter()
            .find(|r| r.key.eq_ignore_ascii_case(&want))?;
        Some((phase.label.clone(), Some(row.key.clone())))
    });
    if tagged.is_some() {
        return tagged;
    }
    if let Some(phase) = todo_phase_label(subject).and_then(|l| by_label(&l)) {
        return Some((phase.label.clone(), None));
    }
    let wanted = normalize(subject);
    phases.iter().find_map(|p| {
        p.rows
            .iter()
            .find(|r| normalize(&r.title) == wanted)
            .map(|r| (p.label.clone(), Some(r.key.clone())))
    })
}

/// `attributeFiles`: folds the whole transcript, since a result lands on an earlier item.
pub fn attribute_files(
    items: &[TranscriptItem],
    phases: &[Phase],
    worktree: &str,
    since: Option<&str>,
) -> Attribution {
    let criteria: HashSet<&str> = phases
        .iter()
        .flat_map(|p| &p.rows)
        .filter(|r| matches!(r.kind, RowKind::Check(_)))
        .map(|r| r.key.as_str())
        .collect();
    let mut refs: HashMap<String, TaskRef> = HashMap::new();
    let mut ref_of = |subject: &str| -> TaskRef {
        refs.entry(subject.to_string())
            .or_insert_with(|| match match_todo(phases, subject) {
                Some((phase, task)) => TaskRef {
                    phase: Some(phase),
                    task: task.filter(|k| !criteria.contains(k.as_str())),
                    subject: subject.to_string(),
                },
                None => TaskRef {
                    phase: None,
                    task: None,
                    subject: subject.to_string(),
                },
            })
            .clone()
    };
    let mut tasks = Tracked::default();
    let mut stale: HashSet<String> = HashSet::new();
    let mut started: HashMap<String, u64> = HashMap::new();
    let mut active: HashSet<String> = HashSet::new();
    let mut clock = 0;
    let mut by_file: HashMap<String, Vec<TaskRef>> = HashMap::new();
    let mut tracked = false;

    for item in items {
        let ItemKind::Tool {
            tool_use_id,
            name,
            input,
            result,
            parent_id,
            ..
        } = &item.kind
        else {
            continue;
        };
        let parent = parent_id.as_deref();
        let parsed = parse(name, input, result.as_ref(), parent);
        if since == Some(tool_use_id.as_str()) && !is_subagent_todo(name, parent) {
            stale.extend(tasks.entries().map(|(k, _)| k.to_string()));
        }
        let paths = match parsed {
            Some(Parsed::Track) => {
                tracked = true;
                // TodoWrite replaces the list and reuses positional ids, so nothing it writes is stale.
                if name == "TodoWrite" {
                    stale.clear();
                }
                tasks::apply(&mut tasks, name, input, result.as_ref(), tool_use_id, false);
                let next: Vec<String> = tasks
                    .entries()
                    .filter(|(_, t)| t.status == Status::InProgress)
                    .map(|(_, t)| t.subject.clone())
                    .collect();
                for subject in &next {
                    if !active.contains(subject) {
                        clock += 1;
                        started.insert(subject.clone(), clock);
                    }
                }
                active = next.into_iter().collect();
                continue;
            }
            Some(Parsed::Edit(paths)) => paths,
            None => continue,
        };
        let candidates: Vec<(TaskRef, i64)> = tasks
            .entries()
            .filter(|(key, t)| {
                t.status == Status::InProgress && !stale.contains(*key) && !t.subject.is_empty()
            })
            .map(|(_, t)| t.subject.clone())
            .collect::<Vec<_>>()
            .into_iter()
            .map(|subject| {
                let at = started.get(&subject).copied().unwrap_or(0) as i64;
                (ref_of(&subject), at)
            })
            .collect();
        // The newest-started in-progress task a plan row names, else the newest unplanned one.
        let newest = |planned: bool| {
            candidates
                .iter()
                .filter(|(r, _)| r.phase.is_some() == planned)
                .fold(None, |best: Option<&(TaskRef, i64)>, c| match best {
                    Some(b) if c.1 <= b.1 => Some(b),
                    _ => Some(c),
                })
                .map(|(r, _)| r.clone())
        };
        let Some(owner) = newest(true).or_else(|| newest(false)) else {
            continue;
        };
        for rel in paths.iter().filter_map(|abs| relative_to(worktree, abs)) {
            let list = by_file.entry(rel).or_default();
            if !list.iter().any(|r| same_ref(r, &owner)) {
                list.push(owner.clone());
            }
        }
    }
    Attribution { by_file, tracked }
}

/// `tasksForFile`: a rename keeps the tasks of its old path.
pub fn tasks_for_file<'a>(a: &'a Attribution, path: &str, old_path: Option<&str>) -> &'a [TaskRef] {
    a.by_file
        .get(path)
        .or_else(|| old_path.and_then(|p| a.by_file.get(p)))
        .map_or(&[], Vec::as_slice)
}
