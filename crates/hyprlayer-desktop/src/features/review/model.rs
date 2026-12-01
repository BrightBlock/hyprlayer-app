//! The review's pure shapes: `threads.ts`, `folderGroups`, `nextUnviewed`, the header's chip,
//! the default verdict, and where each note, thread and composer sits.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use hyprlayer_core::review::diff::ReviewFile;
use hyprlayer_core::runtime::reviews::{ReviewComment, ReviewNote, ReviewView};
use hyprlayer_models::review::{ReviewCommentState, ReviewSide, ReviewStatus, ReviewVerdict};
use hyprlayer_ui::diff::Side;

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

pub fn dirname(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

pub fn basename(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// `localeCompare` without ICU: case folds first, then bytes break the tie.
fn collate(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

pub struct Group<'a> {
    /// `dir/`, or `None` for the root's files.
    pub title: Option<String>,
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
                title: (!dir.is_empty()).then(|| format!("{dir}/")),
                files,
            }
        })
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

pub fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// An open text box: a new thread on a line, a reply, a note's first reply, or an edit.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Compose {
    Line { path: String, side: Side, line: u32 },
    Reply(String),
    Note(String),
    Edit(String),
}

impl Compose {
    /// The suffix of its tracked ids.
    pub fn key(&self) -> String {
        match self {
            Self::Line { side, line, .. } => format!("line:{}:{line}", side_tag(*side)),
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
    for (side, line, compose) in composers.into_iter().filter(|_| lines.is_some()) {
        out.slots
            .entry((side, line))
            .or_default()
            .push(Item::Composer(compose));
    }
    out
}
