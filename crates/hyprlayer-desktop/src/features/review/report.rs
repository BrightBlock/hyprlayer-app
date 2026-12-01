//! `validationReport.ts`: the newest validation report in a transcript, and the parse that stands
//! in until the summarizer's reading lands.

use std::collections::HashMap;
use std::sync::LazyLock;

use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::runtime::providers::{CheckOutcome, ValidationCheck, ValidationSummary};
use regex::Regex;

pub const VALIDATE_PROMPT: &str = "Validate plan";
pub const FIX_VALIDATION_PROMPT: &str = "Fix validation issues";

#[derive(Clone, Debug)]
pub struct FoundReport {
    pub item_id: String,
    pub text: String,
    pub parsed: ValidationSummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Section {
    Status,
    Checks,
    Findings,
    Matches,
    Deviations,
    Issues,
    Manual,
    Recs,
    Gate,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static REPORT_HEADING: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?im)^#{1,4}\s*validation report(?-u:\b)"));
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:#{2,5}\s+(.+?)|\*\*(.+?):?\*\*:?\s*(.*))$"));
static BULLET: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(\s*)(?:[-*]|[0-9]+\.)\s+(?:\[[ xX]\]\s+)?(.*)$"));
static OUTCOME_LABEL: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(pass(ed)?|fail(ed)?)\s*:\s*"));
static NONE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(none|n/a|no (deviations|issues|manual))(?-u:\b)"));
static BOLD: LazyLock<Regex> = LazyLock::new(|| re(r"\*\*(.+?)\*\*"));
static CODE: LazyLock<Regex> = LazyLock::new(|| re(r"`([^`]+)`"));
static SPACE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
static FAIL: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?-u:\b)fail(s|ed|ing)?(?-u:\b)"));
static PASS: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?-u:\b)pass(es|ed)?(?-u:\b)|(?-u:\b)exit(s|ed)? 0(?-u:\b)")
});

fn section_of(title: &str) -> Option<Section> {
    let t = title.to_lowercase();
    let has = |s: &str| t.contains(s);
    Some(if has("gate") {
        Section::Gate
    } else if has("automated") {
        Section::Checks
    } else if has("deviation") {
        Section::Deviations
    } else if has("issue") || has("risk") {
        Section::Issues
    } else if has("matches") {
        Section::Matches
    } else if has("manual") {
        Section::Manual
    } else if has("recommend") {
        Section::Recs
    } else if has("review finding") || has("findings") {
        Section::Findings
    } else if has("implementation") {
        Section::Status
    } else {
        return None;
    })
}

fn plain(text: &str) -> String {
    let text = BOLD.replace_all(text, "$1");
    let text = CODE.replace_all(&text, "$1");
    SPACE.replace_all(&text, " ").trim().to_string()
}

fn outcome_of(text: &str) -> Option<CheckOutcome> {
    if FAIL.is_match(text) {
        Some(CheckOutcome::Fail)
    } else if PASS.is_match(text) {
        Some(CheckOutcome::Pass)
    } else {
        None
    }
}

/// Top-level bullets, except a group label ending in `:` yields its nested items instead.
fn items(lines: &[&str]) -> Vec<String> {
    let mut out: Vec<&str> = Vec::new();
    let mut group = false;
    let mut prose: Vec<&str> = Vec::new();
    for line in lines {
        let Some(m) = BULLET.captures(line) else {
            if !line.trim().is_empty() {
                prose.push(line.trim());
            }
            continue;
        };
        let nested = !m[1].is_empty();
        let text = m.get(2).map_or("", |t| t.as_str().trim());
        if !nested {
            group = plain(text).ends_with(':');
            if !group {
                out.push(text);
            }
        } else if group {
            out.push(text);
        }
    }
    let joined = prose.join(" ");
    if out.is_empty() && !prose.is_empty() {
        out.push(&joined);
    }
    out.into_iter()
        .map(plain)
        .filter(|t| !t.is_empty() && !NONE.is_match(t))
        .collect()
}

fn report_start(text: &str) -> Option<usize> {
    REPORT_HEADING.find(text).map(|m| m.start())
}

pub fn parse(text: &str) -> ValidationSummary {
    let start = report_start(text).unwrap_or(0);
    let mut sections: HashMap<Section, Vec<&str>> = HashMap::new();
    let mut current: Option<Section> = None;
    for line in text[start..].split('\n').skip(1) {
        let heading = HEADING.captures(line.trim()).and_then(|h| {
            let title = h.get(1).or_else(|| h.get(2))?.as_str();
            let rest = h.get(3).map(|r| r.as_str().trim()).unwrap_or("");
            section_of(title).map(|key| (key, rest))
        });
        if let Some((key, rest)) = heading {
            current = Some(key);
            sections.insert(key, if rest.is_empty() { vec![] } else { vec![rest] });
            continue;
        }
        if let Some(lines) = current.and_then(|key| sections.get_mut(&key)) {
            lines.push(line);
        }
    }
    let of = |key| items(sections.get(&key).map_or(&[][..], Vec::as_slice));
    let gate = sections
        .get(&Section::Gate)
        .and_then(|lines| lines.iter().map(|l| l.trim()).find(|l| !l.is_empty()))
        .map(plain);
    ValidationSummary {
        gate,
        checks: of(Section::Checks)
            .into_iter()
            .map(|t| ValidationCheck {
                text: OUTCOME_LABEL.replace(&t, "").into_owned(),
                outcome: outcome_of(&t),
            })
            .collect(),
        issues: of(Section::Deviations)
            .into_iter()
            .chain(of(Section::Issues))
            .collect(),
        notes: Vec::new(),
        manual: of(Section::Manual),
    }
}

fn truthy(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.is_empty())
}

/// The newest report among the session's own replies, after the validate prompt when it was sent inline.
pub fn find(items: &[TranscriptItem], after_prompt: bool) -> Option<FoundReport> {
    let from = match after_prompt {
        false => 0,
        true => {
            items.iter().rposition(|it| {
                matches!(&it.kind, ItemKind::User { prompt_name: Some(p), .. } if p == VALIDATE_PROMPT)
            })? + 1
        }
    };
    items[from..].iter().rev().find_map(|it| match &it.kind {
        ItemKind::Assistant {
            text,
            streaming: false,
            parent_id,
            ..
        } if !truthy(parent_id) => {
            let text = &text[report_start(text)?..];
            Some(FoundReport {
                item_id: it.id.clone(),
                text: text.to_string(),
                parsed: parse(text),
            })
        }
        _ => None,
    })
}
