//! A two-sided line diff with `@codemirror/merge`'s rules: lines break at `\r\n`, `\r` and `\n`,
//! unchanged runs collapse (`collapseUnchanged` margin 3, min 6) and a replace marks its changed
//! characters per line (`intraLineRanges`). Line numbers are 1-based per side.

use std::collections::BTreeSet;
use std::ops::Range;
use std::time::{Duration, Instant};

use similar::{capture_diff_slices, capture_diff_slices_deadline, Algorithm, DiffOp, DiffTag};

const MARGIN: usize = 3;
const MIN_COLLAPSED: usize = 6;
/// Past this the line diff stops optimising: a rewritten 2 MB file would stall the caller.
const LINE_BUDGET: Duration = Duration::from_secs(1);
/// Characters, both sides together, above which a replace marks no words.
const WORD_LIMIT: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    Original,
    Modified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
    /// Changed byte ranges in `text`.
    pub words: Vec<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Line(Line),
    Collapsed { id: u32, count: u32 },
}

/// `None` is a filler opposite the other side's extra line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub left: Option<Line>,
    pub right: Option<Line>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitRow {
    Pair(Pair),
    Collapsed { id: u32, count: u32 },
}

pub struct Diff {
    old: Vec<String>,
    new: Vec<String>,
    hunks: Vec<Hunk>,
    regions: Vec<Region>,
}

/// Line indices are 0-based.
enum Hunk {
    Same {
        old: usize,
        new: usize,
        len: usize,
    },
    Change {
        old: Range<usize>,
        new: Range<usize>,
        old_words: Words,
        new_words: Words,
    },
}

/// Changed byte ranges, per line of a block.
type Words = Vec<Vec<Range<usize>>>;

/// A run of equal or changed lines (or chars): its tag and both sides' ranges.
type Span = (DiffTag, Range<usize>, Range<usize>);

/// The collapsible lines of one `Same` hunk; its id is its index.
struct Region {
    hunk: usize,
    skip: usize,
    count: usize,
}

enum Piece<'a> {
    Same(usize, usize),
    Collapsed(u32, usize),
    Change(&'a Hunk),
}

pub fn diff(original: &str, modified: &str) -> Diff {
    let old = split_lines(original);
    let new = split_lines(modified);
    let deadline = Instant::now() + LINE_BUDGET;
    let ops = capture_diff_slices_deadline(Algorithm::Myers, &old, &new, Some(deadline));
    let mut hunks = Vec::new();
    for (tag, o, n) in spans(&ops) {
        if tag == DiffTag::Equal {
            hunks.push(Hunk::Same {
                old: o.start,
                new: n.start,
                len: o.len(),
            });
        } else {
            let (old_words, new_words) = words(&old[o.clone()], &new[n.clone()]);
            hunks.push(Hunk::Change {
                old: o,
                new: n,
                old_words,
                new_words,
            });
        }
    }
    let last = hunks.len().saturating_sub(1);
    let regions = hunks
        .iter()
        .enumerate()
        .filter_map(|(ix, h)| {
            let Hunk::Same { len, .. } = *h else {
                return None;
            };
            let from = if ix == 0 { 0 } else { MARGIN };
            let to = if ix == last {
                len
            } else {
                len.saturating_sub(MARGIN)
            };
            (to.saturating_sub(from) >= MIN_COLLAPSED).then(|| Region {
                hunk: ix,
                skip: from,
                count: to - from,
            })
        })
        .collect();
    Diff {
        old: old.into_iter().map(str::to_owned).collect(),
        new: new.into_iter().map(str::to_owned).collect(),
        hunks,
        regions,
    }
}

impl Diff {
    pub fn unified(&self, expanded: &BTreeSet<u32>) -> Vec<Row> {
        let mut rows = Vec::new();
        self.walk(expanded, |piece| match piece {
            Piece::Same(o, n) => rows.push(Row::Line(self.same(o, n))),
            Piece::Collapsed(id, count) => rows.push(Row::Collapsed {
                id,
                count: count as u32,
            }),
            Piece::Change(hunk) => {
                let (removed, added) = self.change(hunk);
                rows.extend(removed.into_iter().chain(added).map(Row::Line));
            }
        });
        rows
    }

    pub fn split(&self, expanded: &BTreeSet<u32>) -> Vec<SplitRow> {
        let mut rows = Vec::new();
        self.walk(expanded, |piece| match piece {
            Piece::Same(o, n) => {
                let line = self.same(o, n);
                rows.push(SplitRow::Pair(Pair {
                    left: Some(line.clone()),
                    right: Some(line),
                }));
            }
            Piece::Collapsed(id, count) => rows.push(SplitRow::Collapsed {
                id,
                count: count as u32,
            }),
            Piece::Change(hunk) => {
                let (removed, added) = self.change(hunk);
                let height = removed.len().max(added.len());
                let mut removed = removed.into_iter();
                let mut added = added.into_iter();
                rows.extend((0..height).map(|_| {
                    SplitRow::Pair(Pair {
                        left: removed.next(),
                        right: added.next(),
                    })
                }));
            }
        });
        rows
    }

    /// The collapsed region holding this side's line, so a thread there can expand it.
    pub fn region_of(&self, side: Side, line: u32) -> Option<u32> {
        let ix = (line as usize).checked_sub(1)?;
        self.regions
            .iter()
            .position(|r| {
                let Hunk::Same { old, new, .. } = self.hunks[r.hunk] else {
                    return false;
                };
                let start = match side {
                    Side::Original => old,
                    Side::Modified => new,
                } + r.skip;
                (start..start + r.count).contains(&ix)
            })
            .map(|id| id as u32)
    }

    pub fn one_sided(&self) -> bool {
        self.old.is_empty() || self.new.is_empty()
    }

    /// The text of a 1-based line, without its line break.
    pub fn text(&self, side: Side, line: u32) -> Option<&str> {
        let ix = (line as usize).checked_sub(1)?;
        self.side(side).get(ix).map(String::as_str)
    }

    pub fn line_count(&self, side: Side) -> u32 {
        self.side(side).len() as u32
    }

    fn side(&self, side: Side) -> &[String] {
        match side {
            Side::Original => &self.old,
            Side::Modified => &self.new,
        }
    }

    fn walk<'a>(&'a self, expanded: &BTreeSet<u32>, mut emit: impl FnMut(Piece<'a>)) {
        let mut regions = self.regions.iter().enumerate().peekable();
        for (ix, hunk) in self.hunks.iter().enumerate() {
            let Hunk::Same { old, new, len } = *hunk else {
                emit(Piece::Change(hunk));
                continue;
            };
            let fold = regions
                .next_if(|(_, r)| r.hunk == ix)
                .map(|(id, r)| (id as u32, r))
                .filter(|(id, _)| !expanded.contains(id));
            let mut i = 0;
            while i < len {
                match fold {
                    Some((id, r)) if i == r.skip => {
                        emit(Piece::Collapsed(id, r.count));
                        i += r.count;
                    }
                    _ => {
                        emit(Piece::Same(old + i, new + i));
                        i += 1;
                    }
                }
            }
        }
    }

    fn same(&self, o: usize, n: usize) -> Line {
        Line {
            kind: Kind::Context,
            old: Some(o as u32 + 1),
            new: Some(n as u32 + 1),
            text: self.new[n].clone(),
            words: Vec::new(),
        }
    }

    fn change(&self, hunk: &Hunk) -> (Vec<Line>, Vec<Line>) {
        let Hunk::Change {
            old,
            new,
            old_words,
            new_words,
        } = hunk
        else {
            return Default::default();
        };
        let removed = old
            .clone()
            .zip(old_words)
            .map(|(i, words)| Line {
                kind: Kind::Removed,
                old: Some(i as u32 + 1),
                new: None,
                text: self.old[i].clone(),
                words: words.clone(),
            })
            .collect();
        let added = new
            .clone()
            .zip(new_words)
            .map(|(i, words)| Line {
                kind: Kind::Added,
                old: None,
                new: Some(i as u32 + 1),
                text: self.new[i].clone(),
                words: words.clone(),
            })
            .collect();
        (removed, added)
    }
}

/// Each line's byte range in `text`, without its break; empty text has no lines.
pub(crate) fn line_ranges(text: &str) -> Vec<Range<usize>> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(start..i);
                i += 1;
                start = i;
            }
            b'\r' => {
                lines.push(start..i);
                i += if bytes.get(i + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                start = i;
            }
            _ => i += 1,
        }
    }
    lines.push(start..text.len());
    lines
}

fn split_lines(text: &str) -> Vec<&str> {
    line_ranges(text).into_iter().map(|r| &text[r]).collect()
}

/// `ops` as alternating equal and changed spans, each as long as it runs.
fn spans(ops: &[DiffOp]) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for op in ops {
        let (tag, o, n) = op.as_tag_tuple();
        let tag = if tag == DiffTag::Equal {
            DiffTag::Equal
        } else {
            DiffTag::Replace
        };
        match out.last_mut() {
            Some((last, lo, ln)) if *last == tag => {
                lo.end = o.end;
                ln.end = n.end;
            }
            _ => out.push((tag, o, n)),
        }
    }
    out
}

/// Each line's changed byte ranges, from a char diff of the two blocks joined by `\n`.
fn words(old: &[&str], new: &[&str]) -> (Words, Words) {
    let mut out = (vec![Vec::new(); old.len()], vec![Vec::new(); new.len()]);
    if old.is_empty() || new.is_empty() {
        return out;
    }
    let (a, b) = (Joined::new(old), Joined::new(new));
    if a.chars.len() + b.chars.len() > WORD_LIMIT {
        return out;
    }
    let ops = capture_diff_slices(Algorithm::Myers, &a.chars, &b.chars);
    for (tag, o, n) in spans(&ops) {
        if tag != DiffTag::Equal {
            a.mark(a.bytes(o), &mut out.0);
            b.mark(b.bytes(n), &mut out.1);
        }
    }
    out
}

struct Joined {
    chars: Vec<char>,
    /// Byte offset of each char in the joined text, then its length.
    offsets: Vec<usize>,
    lines: Vec<Range<usize>>,
}

impl Joined {
    fn new(lines: &[&str]) -> Self {
        let joined = lines.join("\n");
        let (mut offsets, chars): (Vec<usize>, Vec<char>) = joined.char_indices().unzip();
        offsets.push(joined.len());
        let lines = lines
            .iter()
            .scan(0, |at, line| {
                let start = *at;
                *at += line.len() + 1;
                Some(start..start + line.len())
            })
            .collect();
        Self {
            chars,
            offsets,
            lines,
        }
    }

    fn bytes(&self, chars: Range<usize>) -> Range<usize> {
        self.offsets[chars.start]..self.offsets[chars.end]
    }

    /// `intraLineRanges`: `range` split per line, minus empty parts and parts that are a whole line.
    fn mark(&self, range: Range<usize>, out: &mut [Vec<Range<usize>>]) {
        let first = self.lines.partition_point(|l| l.end < range.start);
        for (line, words) in self.lines[first..].iter().zip(&mut out[first..]) {
            if line.start >= range.end {
                break;
            }
            let seg = range.start.max(line.start)..range.end.min(line.end);
            if seg.start < seg.end && seg != *line {
                words.push(seg.start - line.start..seg.end - line.start);
            }
        }
    }
}
