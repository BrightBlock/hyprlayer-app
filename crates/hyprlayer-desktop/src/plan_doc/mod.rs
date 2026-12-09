//! `planDoc.ts`: a thoughts plan's title, status, phases and their tasks and checks.

pub mod tracker;

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::{Captures, Regex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckGroup {
    Automated,
    Manual,
}

impl CheckGroup {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Automated => "automated",
            Self::Manual => "manual",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Task,
    /// A box under a phase's Success Criteria, grouped by its Automated or Manual sub-heading.
    Check(Option<CheckGroup>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub key: String,
    pub title: String,
    pub checked: bool,
    /// Its line in `content.split('\n')`.
    pub line: usize,
    pub explicit_id: bool,
    pub kind: RowKind,
}

impl Row {
    pub fn is_manual(&self) -> bool {
        self.kind == RowKind::Check(Some(CheckGroup::Manual))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phase {
    pub label: String,
    pub name: String,
    /// Tasks and checks in document order: keys, toggles and the tracker's rows all index this.
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDoc {
    pub title: String,
    pub status: Option<String>,
    pub author: Option<String>,
    pub overview: String,
    pub phases: Vec<Phase>,
    /// Everything after the frontmatter and title; what a plan without phases shows.
    pub body: String,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static FRONTMATTER: LazyLock<Regex> =
    LazyLock::new(|| re(r"^---\r?\n(?:([\s\S]*?)\r?\n)?---(?:\r?\n|$)"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"^(#{1,6})\s+(.*?)\s*#*\s*$"));
static PHASE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:.*?\s)?Phase\s+([0-9]+[a-z]?)\b\s*(?:[:—–-]\s*)?(.*)$"));
static CHECKBOX: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s*[-*+]\s+\[)([ xX~])(\]\s+)(.*)$"));
static FENCE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(```|~~~)"));
static LEAD_ID: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^\[(P[0-9]+[a-z]?\.[0-9]+)\]\s*"));
static TRAIL_ID: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)<!--\s*id:\s*([A-Za-z0-9_.-]+)\s*-->"));
static COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"<!--.*?-->"));
static CRITERIA: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)success criteria"));
static OVERVIEW: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^overview$"));
static AUTOMATED: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)automated"));
static MANUAL: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)manual"));
static FM_TITLE: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^title:\s*(.*)$"));
static FM_STATUS: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^status:\s*(.*)$"));
static FM_AUTHOR: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^author:\s*(.*)$"));

/// What a parse is keyed on: a re-read of unchanged bytes is not parsed again.
pub fn stamp(content: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

pub fn is_draft(status: Option<&str>) -> bool {
    status.is_none_or(|s| s.is_empty() || s.to_lowercase() == "draft")
}

/// Applies `strip` until nothing changes, so a removal can't leave a new token behind.
pub fn fixed_point(text: &str, strip: impl Fn(&str) -> String) -> String {
    let mut text = text.to_string();
    loop {
        let next = strip(&text);
        if next == text {
            return text;
        }
        text = next;
    }
}

fn frontmatter_value(fm: &str, pattern: &Regex) -> Option<String> {
    let raw = pattern
        .captures(fm)
        .map_or("", |c| c.get(1).map_or("", |m| m.as_str()))
        .trim();
    let unquoted = match raw.as_bytes() {
        [q @ (b'"' | b'\''), .., last] if last == q => &raw[1..raw.len() - 1],
        _ => raw,
    };
    (!matches!(unquoted, "" | "null" | "~")).then(|| unquoted.to_string())
}

fn clean_title(text: &str) -> String {
    let text = LEAD_ID.replace(text, "");
    fixed_point(&text, |t| COMMENT.replace_all(t, "").replace('`', ""))
        .trim()
        .to_string()
}

fn explicit_id(text: &str) -> Option<String> {
    LEAD_ID
        .captures(text)
        .or_else(|| TRAIL_ID.captures(text))
        .map(|c| c[1].to_string())
}

fn check_group(heading: &str) -> Option<CheckGroup> {
    if AUTOMATED.is_match(heading) {
        Some(CheckGroup::Automated)
    } else if MANUAL.is_match(heading) {
        Some(CheckGroup::Manual)
    } else {
        None
    }
}

/// The last path segment on either separator, as `src/lib/path.ts`'s `basename`.
pub fn basename(path: &str) -> &str {
    match path.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() => name,
        _ => path,
    }
}

/// A plan's file name without `.md`, what its chip and tab say before the doc is read.
pub fn stem(path: &str) -> &str {
    let name = basename(path);
    name.strip_suffix(".md").unwrap_or(name)
}

/// `chipLabel`: the stem without a leading `YYYY-MM-DD-`.
pub fn chip_label(path: &str) -> &str {
    let stem = stem(path);
    let dated = stem.len() >= 10
        && stem.bytes().take(10).enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        });
    match dated {
        true => Some(stem[10..].strip_prefix('-').unwrap_or(&stem[10..]))
            .filter(|s| !s.is_empty())
            .unwrap_or(stem),
        false => stem,
    }
}

/// Explicit ids survive edits; positional keys are the fallback and never collide with them.
fn assign_keys(phases: &mut [Phase]) {
    let mut taken = HashSet::new();
    let mut pending = Vec::new();
    for (p, phase) in phases.iter().enumerate() {
        for (i, row) in phase.rows.iter().enumerate() {
            if row.explicit_id && !taken.contains(&row.key) {
                taken.insert(row.key.clone());
            } else {
                pending.push((p, i));
            }
        }
    }
    for (p, i) in pending {
        let label = phases[p].label.clone();
        let mut key = format!("P{label}.{}", i + 1);
        let mut n = 2;
        while taken.contains(&key) {
            key = format!("P{label}.{}~{n}", i + 1);
            n += 1;
        }
        let row = &mut phases[p].rows[i];
        row.key = key.clone();
        row.explicit_id = false;
        taken.insert(key);
    }
}

pub fn parse(content: &str, path: &str) -> PlanDoc {
    let fm_match = FRONTMATTER.captures(content);
    let fm = fm_match
        .as_ref()
        .and_then(|c| c.get(1))
        .map_or("", |m| m.as_str());
    let lines: Vec<&str> = content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let body_start = fm_match.as_ref().map_or(0, |c| {
        let all = &c[0];
        all.split('\n').count() - usize::from(all.ends_with('\n'))
    });

    let mut h1: Option<(String, usize)> = None;
    let mut phases: Vec<Phase> = Vec::new();
    let mut phase_level: Option<usize> = None;
    let mut criteria: Option<(usize, Option<CheckGroup>)> = None;
    let mut overview: Option<(usize, Vec<&str>)> = None;
    let mut overview_text = String::new();
    let mut in_fence = false;

    for (i, &line) in lines.iter().enumerate().skip(body_start) {
        if FENCE.is_match(line) {
            in_fence = !in_fence;
            if let Some((_, kept)) = &mut overview {
                kept.push(line);
            }
            continue;
        }
        let heading = if in_fence {
            None
        } else {
            HEADING.captures(line)
        };
        if let Some(heading) = heading {
            let level = heading[1].len();
            let text = heading.get(2).map_or("", |m| m.as_str());
            if let Some((at, kept)) = &overview {
                if level <= *at {
                    overview_text = kept.join("\n").trim().to_string();
                    overview = None;
                }
            }
            let phase_match = if level <= 3 {
                PHASE.captures(text)
            } else {
                None
            };
            if let Some(found) = phase_match {
                phases.push(Phase {
                    label: found[1].to_string(),
                    name: found[2].trim().to_string(),
                    rows: Vec::new(),
                });
                phase_level = Some(level);
                criteria = None;
                continue;
            }
            if phase_level.is_some_and(|at| level <= at) {
                phase_level = None;
            }
            if criteria.is_some_and(|(at, _)| phase_level.is_none() || level <= at) {
                criteria = None;
            }
            if phase_level.is_some() && CRITERIA.is_match(text) {
                criteria = Some((level, None));
            } else if let Some((_, group)) = &mut criteria {
                *group = check_group(text);
            }
            if level == 1 && h1.is_none() {
                h1 = Some((text.to_string(), i));
            }
            if OVERVIEW.is_match(text) && overview_text.is_empty() {
                overview = Some((level, Vec::new()));
            }
            continue;
        }
        if let Some((_, kept)) = &mut overview {
            kept.push(line);
        }
        if in_fence || phase_level.is_none() {
            continue;
        }
        let Some(boxed) = CHECKBOX.captures(line) else {
            continue;
        };
        let rest = &boxed[4];
        let id = explicit_id(rest);
        let row = Row {
            key: id.clone().unwrap_or_default(),
            title: clean_title(rest),
            checked: matches!(&boxed[2], "x" | "X"),
            line: i,
            explicit_id: id.is_some(),
            kind: match criteria {
                Some((_, group)) => RowKind::Check(group),
                None => RowKind::Task,
            },
        };
        if let Some(phase) = phases.last_mut() {
            phase.rows.push(row);
        }
    }
    if let Some((_, kept)) = overview {
        overview_text = kept.join("\n").trim().to_string();
    }
    assign_keys(&mut phases);

    let h1_line = h1.as_ref().map(|(_, at)| *at);
    let body = lines
        .iter()
        .enumerate()
        .skip(body_start)
        .filter(|(i, _)| Some(*i) != h1_line)
        .map(|(_, l)| *l)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let title = h1
        .map(|(text, _)| text)
        .or_else(|| frontmatter_value(fm, &FM_TITLE))
        .unwrap_or_else(|| {
            let name = basename(path);
            let stem = name.strip_suffix(".md").unwrap_or(name);
            if stem.is_empty() { "Plan" } else { stem }.to_string()
        });
    PlanDoc {
        title,
        status: frontmatter_value(fm, &FM_STATUS),
        author: frontmatter_value(fm, &FM_AUTHOR),
        overview: overview_text,
        phases,
        body,
    }
}

/// Finds the row by explicit id, then key and title, then title after an edit shifted keys;
/// never guesses past that. Keeps the line's `\r`.
pub fn toggle(content: &str, key: &str, title: &str, checked: bool) -> Option<String> {
    let doc = parse(content, "");
    let rows: Vec<&Row> = doc.phases.iter().flat_map(|p| &p.rows).collect();
    let target = rows
        .iter()
        .find(|r| r.explicit_id && r.key == key)
        .or_else(|| rows.iter().find(|r| r.key == key && r.title == title))
        .or_else(|| rows.iter().find(|r| r.title == title))?;
    if target.checked == checked {
        return Some(content.to_string());
    }
    let mut lines: Vec<String> = content.split('\n').map(str::to_string).collect();
    let raw = lines.get(target.line)?;
    let (text, cr) = match raw.strip_suffix('\r') {
        Some(text) => (text, "\r"),
        None => (raw.as_str(), ""),
    };
    let mark = if checked { "x" } else { " " };
    let flipped = CHECKBOX.replace(text, |c: &Captures| {
        format!("{}{mark}{}{}", &c[1], &c[3], &c[4])
    });
    lines[target.line] = format!("{flipped}{cr}");
    Some(lines.join("\n"))
}
