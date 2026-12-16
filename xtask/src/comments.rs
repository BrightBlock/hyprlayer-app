use crate::git::git;
use crate::unit_tests::blank_rust;
use anyhow::{Result, bail};
use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

const MARKERS: &[&str] = &[
    "WHY:",
    "SAFETY:",
    "# Safety",
    "server-compat:",
    "windows:",
    "SPDX-License-Identifier:",
    "@generated",
];

const BASES: &[&str] = &["origin/main", "main"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Line,
    OuterDoc,
    InnerDoc,
    Block,
}

enum Added {
    Whole,
    Lines(Vec<usize>),
}

impl Added {
    fn contains(&self, line: usize) -> bool {
        match self {
            Self::Whole => true,
            Self::Lines(lines) => lines.contains(&line),
        }
    }
}

struct Comment {
    kind: Kind,
    whole_line: bool,
    marked: bool,
}

fn kind_of(text: &str) -> Kind {
    match () {
        _ if text.starts_with("///") && !text.starts_with("////") => Kind::OuterDoc,
        _ if text.starts_with("//!") => Kind::InnerDoc,
        _ if text.starts_with("//") => Kind::Line,
        _ => Kind::Block,
    }
}

fn marked(text: &str) -> bool {
    let body = text
        .trim_start()
        .trim_start_matches(['/', '!', '*'])
        .trim_start();
    MARKERS.iter().any(|m| body.starts_with(m))
}

fn scan_line(line: &str, depth: usize) -> (Option<Comment>, usize) {
    let bytes = line.as_bytes();
    let (mut depth, mut start, mut i) = (depth, (depth > 0).then_some(0), 0);
    while i < bytes.len() {
        let pair = &bytes[i..bytes.len().min(i + 2)];
        match (depth, pair) {
            (0, b"//") => {
                start = start.or(Some(i));
                break;
            }
            (_, b"/*") => {
                start = start.or(Some(i));
                depth += 1;
                i += 2;
            }
            (1.., b"*/") => {
                depth -= 1;
                i += 2;
            }
            _ => i += 1,
        }
    }
    let comment = start.map(|at| {
        let text = &line[at..];
        Comment {
            kind: match at == 0 && !text.starts_with('/') {
                true => Kind::Block,
                false => kind_of(text),
            },
            whole_line: line[..at].trim().is_empty(),
            marked: marked(text),
        }
    });
    (comment, depth)
}

fn unjustified_lines(src: &str) -> Vec<usize> {
    let blanked = blank_rust(src, false);
    let comments: Vec<Option<Comment>> = blanked
        .split('\n')
        .scan(0, |depth, line| {
            let (comment, next) = scan_line(line, *depth);
            *depth = next;
            Some(comment)
        })
        .collect();
    let continues = |prev: Option<&Comment>, c: &Comment| {
        prev.is_some_and(|p| p.whole_line && c.whole_line && p.kind == c.kind)
    };
    comments
        .iter()
        .enumerate()
        .scan(None::<bool>, |prev_ok, (i, comment)| {
            let ok = comment.as_ref().map(|c| {
                c.marked
                    || (prev_ok.unwrap_or(false)
                        && continues(i.checked_sub(1).and_then(|p| comments[p].as_ref()), c))
            });
            *prev_ok = ok;
            Some((i + 1, ok))
        })
        .filter_map(|(line, ok)| (ok == Some(false)).then_some(line))
        .collect()
}

fn base(root: &Path, base: Option<&str>) -> Option<String> {
    base.map(str::to_string).or_else(|| {
        BASES
            .iter()
            .find_map(|r| git(root).args(["merge-base", "HEAD", r]).read().ok())
    })
}

fn added_lines(root: &Path, base: &str) -> Result<BTreeMap<String, Added>> {
    static HUNK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^@@ -\S+ \+(\d+)(?:,(\d+))? @@").expect("a valid pattern"));
    let diff = git(root)
        .args([
            "diff",
            "-U0",
            "-M",
            "--no-color",
            "--no-ext-diff",
            "--no-prefix",
            "--diff-filter=AMR",
            base,
            "--",
            "*.rs",
            ":(exclude)vendor",
        ])
        .read()?;
    let (from_diff, _) = diff.lines().fold(
        (BTreeMap::<String, Vec<usize>>::new(), None::<String>),
        |(mut added, file), line| match (line.strip_prefix("+++ "), HUNK.captures(line)) {
            (Some(path), _) => (added, Some(path.to_string())),
            (None, Some(hunk)) => {
                let start: usize = hunk[1].parse().unwrap_or(0);
                let count: usize = hunk.get(2).map_or(1, |c| c.as_str().parse().unwrap_or(0));
                if let Some(f) = &file {
                    added
                        .entry(f.clone())
                        .or_default()
                        .extend(start..start + count);
                }
                (added, file)
            }
            _ => (added, file),
        },
    );
    let untracked = git(root)
        .args([
            "ls-files",
            "--others",
            "--exclude-standard",
            "--",
            "*.rs",
            ":(exclude)vendor",
        ])
        .read()?;
    Ok(from_diff
        .into_iter()
        .map(|(file, lines)| (file, Added::Lines(lines)))
        .chain(
            untracked
                .lines()
                .filter(|f| !f.is_empty())
                .map(|f| (f.to_string(), Added::Whole)),
        )
        .collect())
}

pub fn check(root: &Path, base_rev: Option<&str>) -> Result<()> {
    let Some(base) = base(root, base_rev) else {
        println!("check-comments: no origin/main or main to diff against, skipped");
        return Ok(());
    };
    let added = added_lines(root, &base)?;
    let hits: Vec<String> = added
        .iter()
        .filter_map(|(file, lines)| {
            std::fs::read_to_string(root.join(file))
                .ok()
                .map(|src| (file, lines, src))
        })
        .flat_map(|(file, lines, src)| {
            let source: Vec<&str> = src.split('\n').collect();
            unjustified_lines(&src)
                .into_iter()
                .filter(|&n| lines.contains(n))
                .map(|n| format!("{file}:{n}: {}", source[n - 1].trim()))
                .collect::<Vec<_>>()
        })
        .collect();
    if !hits.is_empty() {
        bail!(
            "check-comments: {} added comment line(s) break AGENTS.md \"Comments\". Say it with a name, a type or a \
             smaller function and delete the comment. Keep one only for a surprising platform or protocol \
             constraint (start it `// WHY:`), a safety invariant (`// SAFETY:`) or a tool directive; the lines \
             after a marker in the same comment block pass with it:\n  {}",
            hits.len(),
            hits.join("\n  ")
        );
    }
    println!(
        "check-comments: {} changed Rust file(s) since {} add no unjustified comment",
        added.len(),
        crate::git::short(root, &base)
    );
    Ok(())
}
