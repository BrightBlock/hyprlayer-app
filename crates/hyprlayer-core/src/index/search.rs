use std::cmp::Ordering;

use aho_corasick::{AhoCorasick, MatchKind};

use super::indexer::{DocMeta, SortKey, TagMode, ThoughtQuery};

pub(crate) struct TextMatcher {
    needles: Vec<String>,
    ac: AhoCorasick,
}

impl TextMatcher {
    pub(crate) fn new(needles: Vec<String>) -> Option<Self> {
        if needles.is_empty() {
            return None;
        }
        let ac = AhoCorasick::builder()
            .match_kind(MatchKind::Standard)
            .ascii_case_insensitive(true)
            .build(&needles)
            .ok()?;
        Some(Self { needles, ac })
    }

    pub(crate) fn needles(&self) -> &[String] {
        &self.needles
    }

    pub(crate) fn count_each(&self, haystack: &[u8]) -> Vec<u32> {
        let mut counts = vec![0u32; self.needles.len()];
        let mut last_end = vec![0usize; self.needles.len()];
        for m in self.ac.find_overlapping_iter(haystack) {
            let i = m.pattern().as_usize();
            if m.start() >= last_end[i] {
                counts[i] = counts[i].saturating_add(1);
                last_end[i] = m.end();
            }
        }
        counts
    }
}

pub(crate) fn parse_needles(text: Option<&str>) -> Vec<String> {
    text.unwrap_or("")
        .split_whitespace()
        .map(str::to_lowercase)
        .collect()
}

pub(crate) fn passes_filters(q: &ThoughtQuery, meta: &DocMeta) -> bool {
    if !matches_any_ci(&q.types, meta.fm.doc_type.as_deref()) {
        return false;
    }
    if !matches_any_ci(&q.statuses, meta.fm.status.as_deref()) {
        return false;
    }
    if !matches_any_ci(&q.authors, meta.fm.author.as_deref()) {
        return false;
    }
    if !q.projects.is_empty() {
        let hit = q.projects.iter().any(|p| {
            eq_ci_opt(p, meta.project.as_deref()) || eq_ci_opt(p, meta.fm.project.as_deref())
        });
        if !hit {
            return false;
        }
    }
    if !q.scopes.is_empty() && !q.scopes.iter().any(|s| s.eq_ignore_ascii_case(&meta.scope)) {
        return false;
    }
    if !q.tags.is_empty() {
        let has_tag = |t: &String| meta.fm.tags.iter().any(|doc| doc.eq_ignore_ascii_case(t));
        let ok = match q.tag_mode {
            TagMode::And => q.tags.iter().all(has_tag),
            TagMode::Or => q.tags.iter().any(has_tag),
        };
        if !ok {
            return false;
        }
    }
    if q.date_from.is_some() || q.date_to.is_some() {
        let Some(date) = meta.fm.date.as_deref() else {
            return false;
        };
        if q.date_from.as_deref().is_some_and(|from| date < from) {
            return false;
        }
        if q.date_to.as_deref().is_some_and(|to| date > to) {
            return false;
        }
    }
    true
}

pub(crate) fn text_score(matcher: &TextMatcher, meta: &DocMeta, body: &[u8]) -> Option<u32> {
    let title_lc = meta
        .fm
        .title
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    let ticket_lc = meta
        .fm
        .ticket
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    let tags_lc: Vec<String> = meta.fm.tags.iter().map(|t| t.to_lowercase()).collect();
    let body_hits = matcher.count_each(body);

    let mut score: u32 = 0;
    for (i, needle) in matcher.needles().iter().enumerate() {
        let title_hits = count_occurrences(&title_lc, needle);
        // An exact ticket is as strong a signal as the title.
        let ticket_hits = count_occurrences(&ticket_lc, needle);
        let tag_hits = u32::try_from(
            tags_lc
                .iter()
                .filter(|t| t.contains(needle.as_str()))
                .count(),
        )
        .unwrap_or(u32::MAX);
        let body_hits = body_hits[i];
        if title_hits == 0 && ticket_hits == 0 && tag_hits == 0 && body_hits == 0 {
            return None;
        }
        score = score
            .saturating_add(title_hits.saturating_mul(8))
            .saturating_add(ticket_hits.saturating_mul(8))
            .saturating_add(tag_hits.saturating_mul(4))
            .saturating_add(body_hits);
    }
    Some(score)
}

pub(crate) fn compare_docs(
    sort: SortKey,
    has_text: bool,
    a: (&DocMeta, u32),
    b: (&DocMeta, u32),
) -> Ordering {
    let effective = match sort {
        SortKey::Relevance if !has_text => SortKey::Date,
        other => other,
    };
    let ordering = match effective {
        SortKey::Relevance => {
            b.1.cmp(&a.1)
                .then_with(|| date_desc_none_last(a.0, b.0))
                .then_with(|| mtime_desc(a.0, b.0))
        }
        SortKey::Date => date_desc_none_last(a.0, b.0).then_with(|| mtime_desc(a.0, b.0)),
        SortKey::Mtime => mtime_desc(a.0, b.0),
        SortKey::Title => title_asc(a.0, b.0),
    };
    ordering.then_with(|| a.0.id.cmp(&b.0.id))
}

fn count_occurrences(haystack: &str, needle: &str) -> u32 {
    if needle.is_empty() {
        return 0;
    }
    u32::try_from(memchr::memmem::find_iter(haystack.as_bytes(), needle.as_bytes()).count())
        .unwrap_or(u32::MAX)
}

fn matches_any_ci(filters: &[String], value: Option<&str>) -> bool {
    if filters.is_empty() {
        return true;
    }
    match value {
        Some(v) => filters.iter().any(|f| f.eq_ignore_ascii_case(v)),
        None => false,
    }
}

fn eq_ci_opt(filter: &str, value: Option<&str>) -> bool {
    value.is_some_and(|v| filter.eq_ignore_ascii_case(v))
}

fn date_desc_none_last(a: &DocMeta, b: &DocMeta) -> Ordering {
    match (a.fm.date.as_deref(), b.fm.date.as_deref()) {
        (Some(x), Some(y)) => y.cmp(x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn mtime_desc(a: &DocMeta, b: &DocMeta) -> Ordering {
    b.mtime_ms.total_cmp(&a.mtime_ms)
}

fn title_asc(a: &DocMeta, b: &DocMeta) -> Ordering {
    let ta = a.fm.title.as_deref().unwrap_or("").to_lowercase();
    let tb = b.fm.title.as_deref().unwrap_or("").to_lowercase();
    ta.cmp(&tb)
}
