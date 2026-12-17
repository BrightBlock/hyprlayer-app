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
const URL_STOPS: [char; 5] = ['"', '\'', '<', '>', '`'];

pub fn is_image_path(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    EXTENSIONS.iter().any(|ext| {
        name.len() > ext.len()
            && name
                .get(name.len() - ext.len()..)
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
            ('\\', Some(next)) if next.is_ascii_punctuation() || *next == ' ' => {
                out.push(*next);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

fn span_to_stop(text: &str, start: usize, body: usize) -> Range<usize> {
    let end = text[body..]
        .find(|c: char| c.is_whitespace() || URL_STOPS.contains(&c))
        .map_or(text.len(), |offset| body + offset);
    start..end
}

fn uncovered(spans: &[Range<usize>], at: usize) -> bool {
    spans.last().is_none_or(|last| last.end <= at)
}

fn scheme_spans(text: &str) -> Vec<Range<usize>> {
    text.match_indices("://")
        .fold(Vec::new(), |mut spans: Vec<Range<usize>>, (at, _)| {
            if uncovered(&spans, at) {
                let start = text[..at].trim_end_matches(is_scheme_char).len();
                if !text[start..at].eq_ignore_ascii_case("file") {
                    spans.push(span_to_stop(text, start, at + 3));
                }
            }
            spans
        })
}

fn data_spans(text: &str) -> Vec<Range<usize>> {
    text.match_indices("data:")
        .filter(|(at, _)| !text[..*at].ends_with(is_scheme_char))
        .fold(Vec::new(), |mut spans: Vec<Range<usize>>, (at, prefix)| {
            if uncovered(&spans, at) {
                spans.push(span_to_stop(text, at, at + prefix.len()));
            }
            spans
        })
}

fn url_spans(text: &str) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = scheme_spans(text)
        .into_iter()
        .chain(data_spans(text))
        .collect();
    spans.sort_by_key(|span| span.start);
    spans.into_iter().fold(Vec::new(), |mut merged, span| {
        match merged.last_mut() {
            Some(last) if last.end >= span.start => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
        merged
    })
}

fn overlaps(spans: &[Range<usize>], range: &Range<usize>) -> bool {
    let before_end = spans.partition_point(|span| span.start < range.end);
    before_end > 0 && spans[before_end - 1].end > range.start
}

fn starts_between(starts: &[usize], from: usize, end: usize) -> bool {
    starts
        .get(starts.partition_point(|start| *start <= from))
        .is_some_and(|start| *start < end)
}

fn skip_blanks(b: &[u8], from: usize) -> usize {
    from + b[from.min(b.len())..]
        .iter()
        .take_while(|c| matches!(c, b' ' | b'\t'))
        .count()
}

fn alt_end(b: &[u8], from: usize) -> Result<usize, usize> {
    let mut depth = 0usize;
    let mut j = from;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 1,
            b'!' if b.get(j + 1) == Some(&b'[') => return Err(j),
            b'\n' if b.get(j + 1) == Some(&b'\n') => return Err(j),
            b'[' => depth += 1,
            b']' if depth == 0 => return Ok(j),
            b']' => depth -= 1,
            _ => {}
        }
        j += 1;
    }
    Err(b.len())
}

fn angle_end(b: &[u8], from: usize) -> Result<usize, usize> {
    let m = from
        + b[from..]
            .iter()
            .take_while(|c| !matches!(c, b'>' | b'\n' | b'<'))
            .count();
    match b.get(m) {
        Some(b'>') => Ok(m),
        _ => Err(m),
    }
}

fn plain_end(b: &[u8], from: usize) -> usize {
    let mut depth = 0usize;
    let mut m = from;
    while m < b.len() {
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
    m.min(b.len())
}

fn title_end(b: &[u8], from: usize, quote: u8) -> Option<usize> {
    let mut m = from;
    while m < b.len() {
        match b[m] {
            b'\\' => m += 1,
            b'\n' => return None,
            c if c == quote => return Some(m),
            _ => {}
        }
        m += 1;
    }
    None
}

fn closing(b: &[u8], from: usize) -> Option<usize> {
    let at = skip_blanks(b, from);
    let at = match b.get(at) {
        Some(&quote @ (b'"' | b'\'')) => skip_blanks(b, title_end(b, at + 1, quote)? + 1),
        _ => at,
    };
    (b.get(at) == Some(&b')')).then_some(at)
}

fn balanced(target: &str) -> bool {
    let depth = |open: u8, close: u8| {
        target.bytes().try_fold(0usize, |depth, c| match c {
            c if c == open => Some(depth + 1),
            c if c == close => depth.checked_sub(1),
            _ => Some(depth),
        }) == Some(0)
    };
    !target.contains("![")
        && !target.contains(['<', '>', '\n'])
        && depth(b'(', b')')
        && depth(b'[', b']')
}

struct Markdown<'a> {
    text: &'a str,
    starts: &'a [usize],
    ends: Ends,
}

impl Markdown<'_> {
    fn spaced_target(&mut self, from: usize) -> Option<(usize, usize)> {
        let end = self.ends.next(from)?;
        let within = end - from <= MAX_SPACED_TARGET
            && !starts_between(self.starts, from, end)
            && balanced(&self.text[from..end]);
        within
            .then(|| closing(self.text.as_bytes(), end))
            .flatten()
            .map(|close| (end, close))
    }

    fn images(mut self) -> Vec<(String, Range<usize>)> {
        let text = self.text;
        let b = text.as_bytes();
        let n = b.len();
        let mut found = Vec::new();
        let mut i = 0;
        while i + 1 < n {
            if !(b[i] == b'!' && b[i + 1] == b'[') {
                i += 1;
                continue;
            }
            let start = i;
            let j = match alt_end(b, i + 2) {
                Ok(j) => j,
                Err(resume) => {
                    i = resume;
                    continue;
                }
            };
            if b.get(j + 1) != Some(&b'(') {
                i = j + 1;
                continue;
            }
            let k = skip_blanks(b, j + 2);
            let (raw, after) = match b.get(k) {
                Some(b'<') => match angle_end(b, k + 1) {
                    Ok(m) => (text[k + 1..m].to_string(), m + 1),
                    Err(m) => {
                        i = m.max(k + 1);
                        continue;
                    }
                },
                _ => {
                    let m = plain_end(b, k);
                    (target_text(&text[k..m]), m)
                }
            };
            let target = match closing(b, after) {
                Some(close) => Some((raw, close)),
                None => self
                    .spaced_target(k)
                    .map(|(end, close)| (target_text(&text[k..end]), close)),
            };
            match target {
                Some((raw, close)) => {
                    found.extend(markdown_target(&raw).map(|path| (path, start..close + 1)));
                    i = close + 1;
                }
                None => i = after.max(j + 1),
            }
        }
        found
    }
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

#[derive(Clone, Copy)]
struct Fence {
    mark: char,
    count: usize,
}

fn fence_marker(line: &str) -> Option<Fence> {
    let trimmed = line.trim_start();
    let mark = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let count = trimmed.len() - trimmed.trim_start_matches(mark).len();
    (count >= 3).then_some(Fence { mark, count })
}

fn closes_fence(line: &str, fence: Fence) -> bool {
    let trimmed = line.trim_start();
    let rest = trimmed.trim_start_matches(fence.mark);
    trimmed.len() - rest.len() >= fence.count && rest.trim().is_empty()
}

fn fences(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut open: Option<(usize, Fence)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let end = offset + line.len();
        open = match open {
            None => fence_marker(line).map(|fence| (offset, fence)),
            Some((from, fence)) if closes_fence(line, fence) => {
                out.push(from..end);
                None
            }
            still_open => still_open,
        };
        offset = end;
    }
    out.extend(open.map(|(from, _)| from..text.len()));
    out
}

fn inside(spans: &[Range<usize>], at: usize) -> bool {
    let after = spans.partition_point(|span| span.start <= at);
    after > 0 && spans[after - 1].end > at
}

fn starts_path(text: &str, at: usize) -> bool {
    let rest = &text[at..];
    let shape = (rest.starts_with('/') && !rest.starts_with("//"))
        || is_windows_absolute(rest)
        || rest.starts_with("file:");
    let preceded = || {
        text[..at].chars().next_back().is_none_or(|c| {
            c.is_whitespace() || LEADING.contains(&c) || matches!(c, '=' | ',' | ';')
        })
    };
    shape && preceded() && !attribute_value(&text[..at])
}

fn attribute_value(before: &str) -> bool {
    let name_end = before.trim_end_matches(['"', '\'', '=']);
    let css = before.ends_with("url(") || before.ends_with("url(\"") || before.ends_with("url('");
    let quoted_or_assigned = name_end.len() < before.len();
    let name_start = name_end
        .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .len();
    let name = &name_end[name_start..];
    css || (quoted_or_assigned
        && NOT_A_FILE_ATTRIBUTE
            .iter()
            .any(|attribute| attribute.eq_ignore_ascii_case(name)))
}

fn path_starts(text: &str) -> Vec<usize> {
    let b = text.as_bytes();
    (0..b.len())
        .filter(|at| {
            matches!(b[*at], b'/' | b'\\')
                || b.get(at + 1) == Some(&b':')
                || b[*at..].starts_with(b"file:")
        })
        .filter(|at| text.is_char_boundary(*at) && starts_path(text, *at))
        .collect()
}

fn delimited(text: &str, start: usize, end: usize) -> bool {
    let open = text[..start].chars().next_back().and_then(closer);
    open.is_some_and(|close| text[end..].starts_with(close))
}

fn screenshot_segment(text: &str, start: usize, end: usize) -> bool {
    let path = &text[start..end];
    path.rfind(['/', '\\']).is_some_and(|sep| {
        SCREENSHOT_STEMS.iter().any(|stem| {
            path[sep + 1..]
                .strip_prefix(stem)
                .is_some_and(|rest| rest.starts_with(' '))
        })
    })
}

fn candidate(text: &str, span: Range<usize>, urls: &[Range<usize>]) -> Option<String> {
    let raw = &text[span.clone()];
    let path = match raw.starts_with("file:") {
        true => file_url(raw)?,
        false => raw.to_string(),
    };
    (!overlaps(urls, &span) && !path.contains("://") && is_image_path(&path)).then_some(path)
}

struct Bare<'a> {
    text: &'a str,
    skip: &'a [Range<usize>],
    urls: &'a [Range<usize>],
    starts: &'a [usize],
}

impl Bare<'_> {
    fn spaced_path(&self, at: usize, end: usize, newline: &mut Forward) -> bool {
        end - at <= MAX_SPACED_TARGET
            && newline.next(at).is_none_or(|line| line > end)
            && !starts_between(self.starts, at, end)
            && (delimited(self.text, at, end) || screenshot_segment(self.text, at, end))
    }

    fn paths(&self) -> Vec<(usize, String)> {
        let mut ends = Ends::new(self.text);
        let mut space = Forward::new(self.text, char::is_whitespace);
        let mut newline = Forward::new(self.text, |c| c == '\n');
        let mut out = Vec::new();
        let mut resume = 0;
        for &at in self.starts {
            if at < resume || inside(self.skip, at) || inside(self.urls, at) {
                continue;
            }
            let Some(end) = ends.next(at) else {
                break;
            };
            let spaced = space.next(at).is_some_and(|gap| gap < end);
            let path = (!spaced || self.spaced_path(at, end, &mut newline))
                .then(|| candidate(self.text, at..end, self.urls))
                .flatten();
            if !spaced || path.is_some() {
                resume = end;
            }
            out.extend(path.map(|path| (at, path)));
        }
        out
    }
}

pub fn in_text(text: &str) -> Vec<String> {
    if !names_an_image(text) {
        return Vec::new();
    }
    let fenced = fences(text);
    let urls = url_spans(text);
    let starts = path_starts(text);
    let images: Vec<(String, Range<usize>)> = Markdown {
        text,
        starts: &starts,
        ends: Ends::new(text),
    }
    .images()
    .into_iter()
    .filter(|(_, span)| !inside(&fenced, span.start))
    .collect();
    let mut skip: Vec<Range<usize>> = fenced
        .into_iter()
        .chain(images.iter().map(|(_, span)| span.clone()))
        .collect();
    skip.sort_by_key(|span| span.start);
    let bare = Bare {
        text,
        skip: &skip,
        urls: &urls,
        starts: &starts,
    }
    .paths();
    let mut located: Vec<(usize, String)> = images
        .into_iter()
        .map(|(path, span)| (span.start, path))
        .chain(bare)
        .collect();
    located.sort_by_key(|(at, _)| *at);
    let mut seen = HashSet::new();
    located
        .into_iter()
        .map(|(_, path)| path)
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

pub fn names(text: &str, path: &str) -> bool {
    text == path || in_text(text).iter().any(|named| named == path)
}
