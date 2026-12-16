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
const TRAILING: &[char] = &[
    '.', ',', ';', ':', '!', '?', ')', ']', '}', '>', '"', '\'', '`', '*', '_', '”', '’', '」',
    '»', '）', '。', '、', '，', '；', '：', '！', '？', '…', '—', '–',
];
const SCREENSHOT_STEMS: [&str; 5] = [
    "Screenshot",
    "Screen",
    "CleanShot",
    "Bildschirmfoto",
    "Capture",
];
const MAX_JOINED: usize = 8;
const MAX_SPACED_TARGET: usize = 512;
const MAX_EMBEDDED_WORD: usize = 4096;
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

fn is_absolute(path: &str) -> bool {
    (path.starts_with('/') && !path.starts_with("//")) || is_windows_absolute(path)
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
    paths: Vec<String>,
    spans: Vec<Range<usize>>,
}

fn markdown_images(text: &str) -> Markdown {
    let b = text.as_bytes();
    let n = b.len();
    let mut found = Markdown {
        paths: Vec::new(),
        spans: Vec::new(),
    };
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
            match spaced_target(text, k) {
                Some(close) => {
                    found.spans.push(start..close + 1);
                    found.paths.extend(markdown_target(&text[k..close]));
                    i = close + 1;
                }
                None => i = after.max(j + 1),
            }
            continue;
        }
        found.spans.push(start..after + 1);
        found.paths.extend(markdown_target(&raw));
        i = after + 1;
    }
    found
}

fn spaced_target(text: &str, from: usize) -> Option<usize> {
    let line = &text[from..];
    let line = &line[..line.find('\n').unwrap_or(line.len()).min(MAX_SPACED_TARGET)];
    line.char_indices()
        .filter(|(_, c)| *c == ')')
        .map(|(at, _)| at)
        .find(|at| is_image_path(line[..*at].trim_end()))
        .map(|at| from + at)
}

fn closer(open: char) -> Option<char> {
    PAIRS.iter().find(|(o, _)| *o == open).map(|(_, c)| *c)
}

fn trimmed(candidate: &str) -> &str {
    let start = candidate.trim_start_matches(LEADING);
    let mut end = start;
    while !is_image_path(end) {
        match end.strip_suffix(TRAILING) {
            Some(shorter) => end = shorter,
            None => break,
        }
    }
    end
}

fn bare_path(candidate: &str) -> Option<String> {
    let path = trimmed(candidate);
    let path = match path.starts_with("file:") {
        true => file_url(path)?,
        false if path.contains("://") || !is_absolute(path) => return None,
        false => path.to_string(),
    };
    is_image_path(&path).then_some(path)
}

fn embedded(word: &str) -> Option<&str> {
    if word.len() > MAX_EMBEDDED_WORD {
        return None;
    }
    let at = word
        .char_indices()
        .find(|(at, c)| {
            matches!(c, '=' | '"' | '\'')
                && is_absolute(word[at + c.len_utf8()..].trim_start_matches(['"', '\'']))
        })
        .map(|(at, _)| at)?;
    let name: String = word[..at]
        .chars()
        .rev()
        .skip_while(|c| matches!(c, '"' | '\'' | '='))
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let attribute = NOT_A_FILE_ATTRIBUTE.contains(&name.to_ascii_lowercase().as_str());
    let css = word[..at].ends_with("url(");
    (!attribute && !css).then(|| &word[at + 1..])
}

fn word_paths(word: &str) -> Vec<String> {
    let direct = bare_paths(word);
    match direct.is_empty() {
        true => embedded(word).map(bare_paths).unwrap_or_default(),
        false => direct,
    }
}

fn bare_paths(candidate: &str) -> Vec<String> {
    let parts: Vec<&str> = candidate
        .split(',')
        .filter(|p| !p.trim().is_empty())
        .collect();
    let listed: Vec<String> = parts.iter().filter_map(|p| bare_path(p.trim())).collect();
    match parts.len() > 1 && listed.len() == parts.len() {
        true => listed,
        false => bare_path(candidate).into_iter().collect(),
    }
}

struct Token {
    range: Range<usize>,
    line: usize,
}

fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut line = 0;
    let mut start = None;
    for (at, c) in text.char_indices() {
        match (c.is_whitespace() || matches!(c, '—' | '–'), start) {
            (true, Some(from)) => {
                out.push(Token {
                    range: from..at,
                    line,
                });
                start = None;
            }
            (false, None) => start = Some(at),
            _ => {}
        }
        if c == '\n' {
            line += 1;
        }
    }
    if let Some(from) = start {
        out.push(Token {
            range: from..text.len(),
            line,
        });
    }
    out
}

fn screenshot_stem(token: &str) -> bool {
    let token = token.trim_start_matches(LEADING);
    is_absolute(token)
        && !is_image_path(trimmed(token))
        && token
            .rsplit(['/', '\\'])
            .next()
            .is_some_and(|last| SCREENSHOT_STEMS.contains(&last))
}

fn joined_until(
    text: &str,
    words: &[Token],
    from: usize,
    done: impl Fn(&str) -> Option<usize>,
) -> Option<(usize, usize)> {
    let line = words[from].line;
    words
        .iter()
        .enumerate()
        .skip(from)
        .take(MAX_JOINED)
        .take_while(|(_, w)| w.line == line)
        .find_map(|(at, w)| done(&text[w.range.clone()]).map(|end| (at, w.range.start + end)))
}

fn bare(text: &str, spans: &[Range<usize>]) -> Vec<String> {
    let words = tokens(text);
    let mut out = Vec::new();
    let mut span = spans.iter().peekable();
    let mut i = 0;
    while i < words.len() {
        let range = words[i].range.clone();
        while span.peek().is_some_and(|s| s.end <= range.start) {
            span.next();
        }
        if span.peek().is_some_and(|s| s.start < range.end) {
            i += 1;
            continue;
        }
        let word = &text[range.clone()];
        let after_css = i > 0 && text[words[i - 1].range.clone()].ends_with("url(");
        let open = word
            .chars()
            .next()
            .and_then(|c| closer(c).map(|close| (c, close)));
        let delimited = open.and_then(|(o, close)| {
            let inner = range.start + o.len_utf8();
            let closes_here = text[inner..range.end].find(close);
            match closes_here {
                Some(_) => None,
                None => joined_until(text, &words, i + 1, |w| w.find(close))
                    .map(|(last, end)| (last, inner..end)),
            }
        });
        let screenshot = delimited.is_none() && screenshot_stem(word);
        let joined = delimited.or_else(|| {
            screenshot
                .then(|| {
                    joined_until(text, &words, i + 1, |w| {
                        is_image_path(trimmed(w)).then_some(w.len())
                    })
                })
                .flatten()
                .map(|(last, end)| (last, range.start..end))
        });
        match joined {
            Some((last, candidate)) => {
                out.extend(bare_paths(&text[candidate]));
                i = last + 1;
            }
            None => {
                if !after_css {
                    out.extend(word_paths(word));
                }
                i += 1;
            }
        }
    }
    out
}

pub fn in_text(text: &str) -> Vec<String> {
    if !names_an_image(text) {
        return Vec::new();
    }
    let markdown = markdown_images(text);
    let mut seen = HashSet::new();
    markdown
        .paths
        .into_iter()
        .chain(bare(text, &markdown.spans))
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

pub fn names(text: &str, path: &str) -> bool {
    text == path || in_text(text).iter().any(|named| named == path)
}
