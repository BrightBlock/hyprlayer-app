//! A body's ATX headings and fenced code, by source range: the rail's contents (`extractHeadings`),
//! and what the preview's rendered text is checked against.

use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    /// The heading's text, marks and closing hashes excluded.
    pub text: Range<usize>,
    /// 0-based.
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fence {
    pub lang: String,
    pub code: Range<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outline {
    pub headings: Vec<Heading>,
    pub fences: Vec<Fence>,
}

impl Outline {
    /// `extractHeadings`: the contents list `##` through `####`.
    pub fn contents(&self) -> impl Iterator<Item = &Heading> {
        self.headings.iter().filter(|h| (2..=4).contains(&h.level))
    }
}

struct Open {
    marker: char,
    len: usize,
    lang: String,
    from: usize,
}

fn fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let rest = line
        .strip_prefix("   ")
        .or(line.strip_prefix("  "))
        .or(line.strip_prefix(' '))
        .unwrap_or(line);
    let marker = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = rest.chars().take_while(|c| *c == marker).count();
    (len >= 3).then(|| (marker, len, rest[len..].trim()))
}

fn heading(line: &str, start: usize) -> Option<(u8, Range<usize>)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];
    let level = rest.chars().take_while(|c| *c == '#').count();
    let after = &rest[level..];
    if indent > 3
        || !(1..=6).contains(&level)
        || !(after.is_empty() || after.starts_with([' ', '\t']))
    {
        return None;
    }
    let body = after.trim();
    let closed = body.trim_end_matches('#');
    let text = if closed.is_empty() || closed.ends_with([' ', '\t']) {
        closed.trim_end()
    } else {
        body
    };
    let from = start + indent + level + (after.len() - after.trim_start().len());
    Some((level as u8, from..from + text.len()))
}

pub fn outline(body: &str) -> Outline {
    let mut out = Outline::default();
    let mut open: Option<Open> = None;
    let mut start = 0usize;
    for (line_no, raw) in body.split_inclusive('\n').enumerate() {
        let line = raw.trim_end_matches(['\n', '\r']);
        match (&open, fence_marker(line)) {
            (Some(o), Some((m, len, rest))) if m == o.marker && len >= o.len && rest.is_empty() => {
                let code = o.from..start.saturating_sub(1).max(o.from);
                out.fences.push(Fence {
                    lang: o.lang.clone(),
                    code,
                });
                open = None;
            }
            (Some(_), _) => {}
            (None, Some((marker, len, info))) if !(marker == '`' && info.contains('`')) => {
                open = Some(Open {
                    marker,
                    len,
                    lang: info.split_whitespace().next().unwrap_or("").to_string(),
                    from: start + raw.len(),
                });
            }
            (None, _) => {
                if let Some((level, text)) = heading(line, start) {
                    out.headings.push(Heading {
                        level,
                        text,
                        line: line_no,
                    });
                }
            }
        }
        start += raw.len();
    }
    out
}
