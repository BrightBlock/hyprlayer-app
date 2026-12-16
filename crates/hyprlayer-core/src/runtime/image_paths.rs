use std::collections::HashSet;
use std::ops::Range;

const EXTENSIONS: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];
const PAIRS: [(char, char); 11] = [
    ('"', '"'),
    ('\'', '\''),
    ('`', '`'),
    ('<', '>'),
    ('(', ')'),
    ('[', ']'),
    ('“', '”'),
    ('‘', '’'),
    ('「', '」'),
    ('«', '»'),
    ('（', '）'),
];
const LEADING: &[char] = &[
    '"', '\'', '`', '<', '(', '[', '{', '“', '‘', '「', '«', '（', '*', '_', '—', '–',
];
const SCREENSHOT_STEMS: [&str; 5] = [
    "Screenshot",
    "Screen",
    "CleanShot",
    "Bildschirmfoto",
    "Capture",
];
const MAX_SPACED_TARGET: usize = 512;
const NOT_A_FILE_ATTRIBUTE: [&str; 5] = ["src", "href", "url", "action", "srcset"];

pub fn is_image_path(path: &str) -> bool {
    EXTENSIONS.iter().any(|ext| {
        path.len() > ext.len()
            && path
                .get(path.len() - ext.len()..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(ext))
    })
}

fn names_an_image(text: &str) -> bool {
    text.match_indices('.').any(|(at, _)| {
        EXTENSIONS.iter().any(|ext| {
            text.get(at..at + ext.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(ext))
        })
    })
}

fn is_windows_absolute(path: &str) -> bool {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let bytes = path.as_bytes();
    let drive = bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let unc = path
        .strip_prefix("\\\\")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_alphanumeric());
    drive || unc
}

fn target_text(raw: &str) -> String {
    match is_windows_absolute(raw) {
        true => raw.to_string(),
        false => unescaped(raw),
    }
}

fn percent_decoded(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let hex = |b: u8| char::from(b).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = (bytes[at] == b'%')
            .then(|| Some((hex(*bytes.get(at + 1)?)?, hex(*bytes.get(at + 2)?)?)))
            .flatten();
        match escaped {
            Some((high, low)) => {
                out.push(high << 4 | low);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn file_url(target: &str) -> Option<String> {
    let rest = target.strip_prefix("file:")?;
    let path = match rest.strip_prefix("//") {
        Some(authority) if authority.starts_with('/') => authority,
        Some(authority) => match authority.strip_prefix("localhost") {
            Some(local) => local.strip_prefix('/').map(|_| local)?,
            None => {
                let share = percent_decoded(authority)?;
                return share
                    .split_once('/')
                    .filter(|(host, _)| !host.is_empty())
                    .map(|(host, path)| format!("\\\\{host}\\{}", path.replace('/', "\\")));
            }
        },
        None => rest,
    };
    let decoded = percent_decoded(path)?;
    let drive = decoded.as_bytes();
    let windows = drive.len() > 3 && drive[2] == b':' && drive[1].is_ascii_alphabetic();
    Some(match windows {
        true => decoded[1..].to_string(),
        false => decoded,
    })
}

fn is_remote(target: &str) -> bool {
    target.contains("://")
        || target.starts_with("//")
        || target.starts_with("data:")
        || target.starts_with('#')
}

fn markdown_target(raw: &str) -> Option<String> {
    let target = raw.trim();
    let path = match target.starts_with("file:") {
        true => file_url(target)?,
        false if is_remote(target) => return None,
        false => percent_decoded(target).unwrap_or_else(|| target.to_string()),
    };
    is_image_path(&path).then_some(path)
}

fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some(next)) if next.is_ascii_punctuation() => {
                out.push(*next);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

struct Markdown {
    found: Vec<(String, Range<usize>)>,
}

fn markdown_images(text: &str, ends: &mut Ends) -> Markdown {
    let b = text.as_bytes();
    let n = b.len();
    let mut found = Markdown { found: Vec::new() };
    let mut i = 0;
    'scan: while i + 1 < n {
        if !(b[i] == b'!' && b[i + 1] == b'[') {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i + 2;
        while j < n && b[j] != b']' {
            if (b[j] == b'!' && b.get(j + 1) == Some(&b'['))
                || (b[j] == b'\n' && b.get(j + 1) == Some(&b'\n'))
            {
                i = j;
                continue 'scan;
            }
            j += 1;
        }
        if b.get(j + 1) != Some(&b'(') {
            i = j + 1;
            continue;
        }
        let mut k = j + 2;
        while k < n && matches!(b[k], b' ' | b'\t') {
            k += 1;
        }
        let (raw, mut after) = match b.get(k) {
            Some(b'<') => {
                let mut m = k + 1;
                while m < n && !matches!(b[m], b'>' | b'\n' | b'<') {
                    m += 1;
                }
                if b.get(m) != Some(&b'>') {
                    i = m.max(k + 1);
                    continue;
                }
                (text[k + 1..m].to_string(), m + 1)
            }
            _ => {
                let mut depth = 0usize;
                let mut m = k;
                while m < n {
                    match b[m] {
                        b'\\' => m += 1,
                        b'(' => depth += 1,
                        b')' if depth == 0 => break,
                        b')' => depth -= 1,
                        c if c.is_ascii_whitespace() => break,
                        _ => {}
                    }
                    m += 1;
                }
                let m = m.min(n);
                (target_text(&text[k..m]), m)
            }
        };
        while after < n && matches!(b[after], b' ' | b'\t') {
            after += 1;
        }
        if let Some(&quote @ (b'"' | b'\'')) = b.get(after) {
            let mut m = after + 1;
            while m < n && b[m] != quote && b[m] != b'\n' {
                m += 1;
            }
            after = m + 1;
            while after < n && matches!(b[after], b' ' | b'\t') {
                after += 1;
            }
        }
        if b.get(after) != Some(&b')') {
            match spaced_target(text, k, ends) {
                Some(close) => {
                    found.found.extend(
                        markdown_target(text[k..close].trim_end()).map(|p| (p, start..close + 1)),
                    );
                    i = close + 1;
                }
                None => i = after.max(j + 1),
            }
            continue;
        }
        found
            .found
            .extend(markdown_target(&raw).map(|p| (p, start..after + 1)));
        i = after + 1;
    }
    found
}

fn spaced_target(text: &str, from: usize, ends: &mut Ends) -> Option<usize> {
    let end = ends.next(from)?;
    let close = end + text[end..].len() - text[end..].trim_start_matches([' ', '\t']).len();
    let within = end - from <= MAX_SPACED_TARGET && !text[from..end].contains('\n');
    (within && text[close..].starts_with(')')).then_some(close)
}

fn closer(open: char) -> Option<char> {
    PAIRS.iter().find(|(o, _)| *o == open).map(|(_, c)| *c)
}

fn extension_end(text: &str, dot: usize) -> Option<usize> {
    let end = EXTENSIONS.iter().find_map(|ext| {
        text.get(dot..dot + ext.len())
            .filter(|s| s.eq_ignore_ascii_case(ext))
            .map(|_| dot + ext.len())
    })?;
    let mut rest = text[end..].chars();
    let bounded = match rest.next() {
        None => true,
        Some('.') => !rest.next().is_some_and(char::is_alphanumeric),
        Some(c) => !(c.is_alphanumeric() || matches!(c, '_' | '-')),
    };
    bounded.then_some(end)
}

struct Ends {
    all: Vec<usize>,
    at: usize,
}

impl Ends {
    fn new(text: &str) -> Self {
        Self {
            all: text
                .match_indices('.')
                .filter_map(|(dot, _)| extension_end(text, dot))
                .collect(),
            at: 0,
        }
    }

    fn next(&mut self, from: usize) -> Option<usize> {
        while self.all.get(self.at).is_some_and(|end| *end <= from) {
            self.at += 1;
        }
        self.all.get(self.at).copied()
    }
}

struct Forward<'a> {
    text: &'a str,
    found: Option<(usize, Option<usize>)>,
    matches: fn(char) -> bool,
}

impl<'a> Forward<'a> {
    fn new(text: &'a str, matches: fn(char) -> bool) -> Self {
        Self {
            text,
            found: None,
            matches,
        }
    }

    fn next(&mut self, from: usize) -> Option<usize> {
        match self.found {
            Some((searched, hit)) if searched <= from && hit.is_none_or(|h| h >= from) => hit,
            _ => {
                let hit = self.text[from..].find(self.matches).map(|at| from + at);
                self.found = Some((from, hit));
                hit
            }
        }
    }
}

fn fences(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut open: Option<usize> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let fence = line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~");
        match (fence, open) {
            (true, None) => open = Some(offset),
            (true, Some(from)) => {
                out.push(from..offset + line.len());
                open = None;
            }
            _ => {}
        }
        offset += line.len();
    }
    out.extend(open.map(|from| from..text.len()));
    out
}

fn inside(spans: &[Range<usize>], at: usize) -> bool {
    let after = spans.partition_point(|span| span.start <= at);
    after > 0 && spans[after - 1].end > at
}

fn starts_path(text: &str, at: usize) -> bool {
    let rest = &text[at..];
    let before = text[..at].chars().next_back();
    let preceded = before
        .is_none_or(|c| c.is_whitespace() || LEADING.contains(&c) || matches!(c, '=' | ',' | ';'));
    let shape = (rest.starts_with('/') && !rest.starts_with("//"))
        || is_windows_absolute(rest)
        || rest.starts_with("file:");
    preceded && shape && !attribute_value(&text[..at])
}

fn attribute_value(before: &str) -> bool {
    let name_end = before.trim_end_matches(['"', '\'', '=']);
    let css = before.ends_with("url(") || before.ends_with("url(\"") || before.ends_with("url('");
    let quoted_or_assigned = name_end.len() < before.len();
    let name: String = name_end
        .chars()
        .rev()
        .take(16)
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    css || (quoted_or_assigned
        && NOT_A_FILE_ATTRIBUTE.contains(&name.to_ascii_lowercase().as_str()))
}

fn delimited(text: &str, start: usize, end: usize) -> bool {
    let open = text[..start].chars().next_back().and_then(closer);
    open.is_some_and(|close| text[end..].starts_with(close))
}

fn screenshot_segment(text: &str, start: usize, end: usize) -> bool {
    let path = &text[start..end];
    let Some(sep) = path.rfind(['/', '\\']) else {
        return false;
    };
    let named = SCREENSHOT_STEMS
        .iter()
        .any(|stem| path[sep + 1..].starts_with(&format!("{stem} ")));
    let another_starts = path[..sep]
        .char_indices()
        .any(|(at, c)| c.is_whitespace() && starts_path(text, start + at + c.len_utf8()));
    named && !another_starts
}

fn candidate(text: &str, start: usize, end: usize) -> Option<String> {
    let raw = &text[start..end];
    let path = match raw.starts_with("file:") {
        true => file_url(raw)?,
        false => raw.to_string(),
    };
    (!path.contains("://") && is_image_path(&path)).then_some(path)
}

fn bare(text: &str, skip: &[Range<usize>], ends: &mut Ends) -> Vec<String> {
    let mut space = Forward::new(text, char::is_whitespace);
    let mut newline = Forward::new(text, |c| c == '\n');
    let mut out = Vec::new();
    let mut resume = 0;
    for (at, _) in text.char_indices() {
        if at < resume || inside(skip, at) || !starts_path(text, at) {
            continue;
        }
        let Some(end) = ends.next(at) else {
            break;
        };
        let spaced = space.next(at).is_some_and(|gap| gap < end);
        let accepted = match spaced {
            false => true,
            true => {
                end - at <= MAX_SPACED_TARGET
                    && newline.next(at).is_none_or(|line| line > end)
                    && (delimited(text, at, end) || screenshot_segment(text, at, end))
            }
        };
        if let Some(path) = accepted.then(|| candidate(text, at, end)).flatten() {
            out.push(path);
            resume = end;
        }
    }
    out
}

pub fn in_text(text: &str) -> Vec<String> {
    if !names_an_image(text) {
        return Vec::new();
    }
    let fenced = fences(text);
    let mut ends = Ends::new(text);
    let markdown = markdown_images(text, &mut ends);
    let kept: Vec<(String, Range<usize>)> = markdown
        .found
        .into_iter()
        .filter(|(_, span)| !inside(&fenced, span.start))
        .collect();
    let mut skip: Vec<Range<usize>> = fenced
        .into_iter()
        .chain(kept.iter().map(|(_, span)| span.clone()))
        .collect();
    skip.sort_by_key(|span| span.start);
    let mut ends = Ends::new(text);
    let mut seen = HashSet::new();
    kept.into_iter()
        .map(|(path, _)| path)
        .chain(bare(text, &skip, &mut ends))
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

pub fn names(text: &str, path: &str) -> bool {
    text == path || in_text(text).iter().any(|named| named == path)
}
