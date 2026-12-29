//! The review's pure shapes: `threads.ts`, `folderGroups`, `taskGroups`, `nextUnviewed`, the
//! header's chip, the default verdict, and where each note, thread and composer sits.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use hyprlayer_core::review::diff::ReviewFile;
use hyprlayer_core::runtime::reviews::{ReviewComment, ReviewNote, ReviewView};
use hyprlayer_models::review::{ReviewCommentState, ReviewSide, ReviewStatus, ReviewVerdict};
use hyprlayer_ui::diff::Side;
use serde::{Deserialize, Serialize};

use super::attribution::{Attribution, tasks_for_file};
use crate::plan_doc::{Phase, RowKind};

pub struct Thread<'a> {
    pub root: &'a ReviewComment,
    pub replies: Vec<&'a ReviewComment>,
}

impl Thread<'_> {
    pub fn size(&self) -> usize {
        1 + self.replies.len()
    }
}

/// The server keeps the parent it was given, so a reply to a reply still joins the root's thread.
pub fn group_threads(comments: &[ReviewComment]) -> Vec<Thread<'_>> {
    let by_id: HashMap<&str, &ReviewComment> =
        comments.iter().map(|c| (c.id.as_str(), c)).collect();
    let root_of = |c: &'_ ReviewComment| {
        let mut cur = by_id[c.id.as_str()];
        let mut seen = HashSet::new();
        while let Some(parent) = cur.parent_id.as_deref() {
            if !seen.insert(cur.id.as_str()) {
                break;
            }
            match by_id.get(parent) {
                Some(p) => cur = p,
                None => break,
            }
        }
        cur
    };
    let mut sorted: Vec<&ReviewComment> = comments.iter().collect();
    sorted.sort_by(|a, b| {
        a.created_at
            .total_cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut threads: Vec<Thread> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for c in sorted {
        let root = root_of(c);
        let ix = *at.entry(root.id.as_str()).or_insert_with(|| {
            threads.push(Thread {
                root,
                replies: Vec::new(),
            });
            threads.len() - 1
        });
        if c.id != root.id {
            threads[ix].replies.push(c);
        }
    }
    threads
}

/// A thread resolves through its root, and a note's replies through the note.
pub fn open_counts(threads: &[Thread], notes: &[ReviewNote]) -> HashMap<String, usize> {
    let resolved: HashSet<&str> = notes
        .iter()
        .filter(|n| n.resolved)
        .map(|n| n.id.as_str())
        .collect();
    let open_threads = threads
        .iter()
        .filter(|t| {
            !t.root.resolved
                && !t
                    .root
                    .reply_to_note_id
                    .as_deref()
                    .is_some_and(|id| resolved.contains(id))
        })
        .map(|t| (&t.root.path, t.size()));
    let open_notes = notes.iter().filter(|n| !n.resolved).map(|n| (&n.path, 1));
    open_threads
        .chain(open_notes)
        .fold(HashMap::new(), |mut counts, (path, n)| {
            *counts.entry(path.clone()).or_default() += n;
            counts
        })
}

pub use crate::format::{basename, dirname};

/// `localeCompare` without ICU: case folds first, then bytes break the tie.
fn collate(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GroupBy {
    Task,
    #[default]
    Folder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupKind {
    Folder,
    Task,
}

pub struct Group<'a> {
    pub key: String,
    pub kind: GroupKind,
    /// `dir/`, or `None` for the root's files.
    pub title: Option<String>,
    pub detail: Option<String>,
    pub files: Vec<&'a ReviewFile>,
}

/// Root files first, then folders by path: the order prev, next and "i of N" walk.
pub fn folder_groups(files: &[ReviewFile]) -> Vec<Group<'_>> {
    let mut by_dir: BTreeMap<&str, Vec<&ReviewFile>> = BTreeMap::new();
    for f in files {
        by_dir.entry(dirname(&f.path)).or_default().push(f);
    }
    let mut dirs: Vec<(&str, Vec<&ReviewFile>)> = by_dir.into_iter().collect();
    dirs.sort_by(|(a, _), (b, _)| match (a.is_empty(), b.is_empty()) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => collate(a, b),
    });
    dirs.into_iter()
        .map(|(dir, mut files)| {
            files.sort_by(|a, b| collate(&a.path, &b.path));
            Group {
                key: dir.to_string(),
                kind: GroupKind::Folder,
                title: (!dir.is_empty()).then(|| format!("{dir}/")),
                detail: None,
                files,
            }
        })
        .collect()
}

struct TaskGroup<'a> {
    key: String,
    title: Option<String>,
    phase_line: Option<String>,
    optional: bool,
    files: Vec<&'a ReviewFile>,
}

/// Plan order, then unmatched todos, then "Other changes"; a file sits under the first task
/// that touched it.
pub fn task_groups<'a>(
    files: &'a [ReviewFile],
    attribution: &Attribution,
    phases: &[Phase],
) -> Vec<Group<'a>> {
    let group =
        |key: String, title: Option<String>, phase_line: Option<String>, optional| TaskGroup {
            key,
            title,
            phase_line,
            optional,
            files: Vec::new(),
        };
    let mut groups: Vec<TaskGroup> = phases
        .iter()
        .flat_map(|p| {
            let line = format!("Phase {} · {}", p.label, p.name);
            let tasks: Vec<_> = p.rows.iter().filter(|r| r.kind == RowKind::Task).collect();
            std::iter::once(group(
                format!("phase:{}", p.label),
                None,
                Some(line.clone()),
                !tasks.is_empty(),
            ))
            .chain(tasks.into_iter().map(move |t| {
                group(
                    format!("task:{}", t.key),
                    Some(t.title.clone()),
                    Some(line.clone()),
                    false,
                )
            }))
        })
        .fold(Vec::new(), |mut out: Vec<TaskGroup>, g| {
            if !out.iter().any(|o| o.key == g.key) {
                out.push(g);
            }
            out
        });
    let mut sorted: Vec<&ReviewFile> = files.iter().collect();
    sorted.sort_by(|a, b| collate(&a.path, &b.path));
    let mut other = Vec::new();
    for f in sorted {
        let Some(r) = tasks_for_file(attribution, &f.path, f.old_path.as_deref()).first() else {
            other.push(f);
            continue;
        };
        let key = match (&r.phase, &r.task) {
            (None, _) => format!("todo:{}", r.subject),
            (Some(_), Some(task)) => format!("task:{task}"),
            (Some(phase), None) => format!("phase:{phase}"),
        };
        let ix = groups.iter().position(|g| g.key == key).unwrap_or_else(|| {
            groups.push(group(key, Some(r.subject.clone()), None, false));
            groups.len() - 1
        });
        let g = &mut groups[ix];
        g.title.get_or_insert_with(|| r.subject.clone());
        g.files.push(f);
    }
    let phase_name = |key: &str| {
        phases
            .iter()
            .find(|p| key == format!("phase:{}", p.label))
            .map(|p| match p.name.is_empty() {
                true => format!("Phase {}", p.label),
                false => p.name.clone(),
            })
    };
    groups
        .into_iter()
        .filter(|g| !(g.optional && g.files.is_empty()))
        .map(|g| {
            let count = (!g.files.is_empty()).then(|| plural(g.files.len(), "file"));
            let detail = [g.phase_line, count]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            Group {
                title: g.title.or_else(|| phase_name(&g.key)),
                detail: (!detail.is_empty()).then(|| detail.join(" · ")),
                key: g.key,
                kind: GroupKind::Task,
                files: g.files,
            }
        })
        .chain((!other.is_empty()).then(|| Group {
            key: "other".into(),
            kind: GroupKind::Task,
            title: Some("Other changes".into()),
            detail: None,
            files: other,
        }))
        .collect()
}

pub fn next_unviewed<'a>(
    ordered: &[&'a ReviewFile],
    from: usize,
    viewed: &HashSet<&str>,
) -> Option<&'a ReviewFile> {
    (1..ordered.len())
        .map(|step| ordered[(from + step) % ordered.len()])
        .find(|f| !viewed.contains(f.path.as_str()))
}

pub fn unsent(review: &ReviewView) -> usize {
    review
        .comments
        .iter()
        .filter(|c| {
            matches!(
                c.state,
                ReviewCommentState::Pending | ReviewCommentState::Saved
            )
        })
        .count()
}

pub fn posted(review: &ReviewView, compose: &Compose, anchor: &str, body: &str) -> bool {
    review
        .comments
        .iter()
        .filter(|c| c.body == body)
        .any(|c| match compose {
            Compose::Line { path, side, line } => {
                c.parent_id.is_none()
                    && c.path == *path
                    && c.side == review_side(*side)
                    && c.line == *line
                    && c.anchor_text == anchor
            }
            Compose::Reply(root) => c.parent_id.as_ref() == Some(root),
            Compose::Note(note) => c.reply_to_note_id.as_ref() == Some(note),
            Compose::Edit(id) => c.id == *id,
            Compose::Pending(_) => false,
        })
}

/// Only a change request is ever delivered; other verdicts stay undelivered.
pub fn undelivered(review: &ReviewView) -> bool {
    review
        .rounds
        .last()
        .is_some_and(|r| r.verdict == ReviewVerdict::RequestChanges && !r.delivered)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Undelivered,
    Shipped(u32),
    ChangesRequested { fixing: bool },
    Approved,
}

pub fn chip(review: &ReviewView, pr: Option<u32>, agent_working: bool) -> Option<Chip> {
    match (undelivered(review), pr, &review.status) {
        (true, _, _) => Some(Chip::Undelivered),
        (false, Some(n), _) => Some(Chip::Shipped(n)),
        (false, None, ReviewStatus::ChangesRequested) => Some(Chip::ChangesRequested {
            fixing: agent_working,
        }),
        (false, None, ReviewStatus::Approved) => Some(Chip::Approved),
        (false, None, ReviewStatus::InProgress) => None,
    }
}

pub fn default_verdict(unsent: usize, agent_busy: bool) -> ReviewVerdict {
    if unsent == 0 {
        ReviewVerdict::Approve
    } else if agent_busy {
        ReviewVerdict::Comment
    } else {
        ReviewVerdict::RequestChanges
    }
}

pub fn needs_summary(unsent: usize, verdict: ReviewVerdict, summary: &str) -> bool {
    unsent == 0 && verdict != ReviewVerdict::Approve && summary.trim().is_empty()
}

pub fn side(side: ReviewSide) -> Side {
    match side {
        ReviewSide::Original => Side::Original,
        ReviewSide::Modified => Side::Modified,
    }
}

pub fn review_side(side: Side) -> ReviewSide {
    match side {
        Side::Original => ReviewSide::Original,
        Side::Modified => ReviewSide::Modified,
    }
}

use crate::format::plural;

/// An open text box: a new thread on a line, a reply, a note's first reply, or an edit.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compose {
    Line {
        path: String,
        #[serde(with = "saved_side")]
        side: Side,
        line: u32,
    },
    Pending(String),
    Reply(String),
    Note(String),
    Edit(String),
}

mod saved_side {
    use hyprlayer_models::review::ReviewSide;
    use hyprlayer_ui::diff::Side;
    use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};

    pub fn serialize<S: Serializer>(side: &Side, s: S) -> Result<S::Ok, S::Error> {
        super::review_side(*side).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Side, D::Error> {
        ReviewSide::deserialize(d).map(super::side)
    }
}

impl Compose {
    /// The suffix of its tracked ids.
    pub fn key(&self) -> String {
        match self {
            Self::Line { side, line, .. } => format!("line:{}:{line}", side_tag(*side)),
            Self::Pending(_) => "pending".into(),
            Self::Reply(id) => format!("reply:{id}"),
            Self::Note(id) => format!("note:{id}"),
            Self::Edit(id) => format!("edit:{id}"),
        }
    }
}

pub fn side_tag(side: Side) -> &'static str {
    match side {
        Side::Original => "o",
        Side::Modified => "m",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// A note and the threads answering it, in one box.
    Note {
        id: String,
        replies: Vec<String>,
        outdated: bool,
    },
    /// `context` shows the line it was left on, for one not under its own line.
    Thread {
        root: String,
        outdated: bool,
        context: bool,
    },
    Composer(Compose),
}

#[derive(Default)]
pub struct Placement {
    pub above: Vec<Item>,
    pub slots: BTreeMap<(Side, u32), Vec<Item>>,
}

/// `lines` is each side's line count when the diff shows, `None` for a file shown without one.
/// An outdated item sits where its line was, within what is left of the file.
pub fn place(
    threads: &[Thread],
    notes: &[&ReviewNote],
    lines: Option<[u32; 2]>,
    composers: Vec<(Side, u32, Compose)>,
) -> Placement {
    let mut out = Placement::default();
    let put = |out: &mut Placement, side: Side, current: Option<u32>, line: u32, item: Item| {
        match lines {
            Some(lines) => {
                let count = lines[side as usize].max(1);
                let at = current.unwrap_or_else(|| line.clamp(1, count));
                out.slots.entry((side, at)).or_default().push(item);
            }
            None => out.above.push(item),
        }
    };
    let note_ids: HashSet<&str> = notes.iter().map(|n| n.id.as_str()).collect();
    let mut answers: HashMap<&str, Vec<String>> = HashMap::new();
    let mut loose = Vec::new();
    for t in threads {
        match t.root.reply_to_note_id.as_deref() {
            Some(id) if note_ids.contains(id) => {
                answers.entry(id).or_default().push(t.root.id.clone())
            }
            _ => loose.push(t),
        }
    }
    for n in notes {
        let item = Item::Note {
            id: n.id.clone(),
            replies: answers.remove(n.id.as_str()).unwrap_or_default(),
            outdated: n.current_line.is_none(),
        };
        put(&mut out, Side::Modified, n.current_line, n.line, item);
    }
    for t in loose {
        let root = t.root;
        let outdated = root.current_line.is_none();
        let item = Item::Thread {
            root: root.id.clone(),
            outdated,
            context: lines.is_none() || outdated,
        };
        put(
            &mut out,
            side(root.side),
            root.current_line,
            root.line,
            item,
        );
    }
    for (side, line, compose) in composers {
        let item = Item::Composer(compose);
        put(&mut out, side, Some(line), line, item);
    }
    out
}
