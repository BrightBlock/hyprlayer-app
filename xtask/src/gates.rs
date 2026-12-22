use crate::unit_tests::blank_rust;
use anyhow::{Context, Result, bail};
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

const ROOTS: [&str; 2] = ["crates/hyprlayer-e2e/tests", "crates/hyprlayer-e2e/src"];
const PLATFORMS: [&str; 3] = ["linux", "macos", "windows"];
const MIN_WORDS: usize = 4;
const MIN_CONTENT_WORDS: usize = 3;
const FILLER: &[&str] = &[
    "a",
    "an",
    "the",
    "this",
    "that",
    "these",
    "it",
    "its",
    "it's",
    "is",
    "are",
    "be",
    "been",
    "was",
    "were",
    "do",
    "does",
    "doesn't",
    "don't",
    "did",
    "didn't",
    "not",
    "no",
    "on",
    "in",
    "at",
    "for",
    "of",
    "to",
    "there",
    "here",
    "yet",
    "some",
    "reason",
    "reasons",
    "work",
    "works",
    "working",
    "fail",
    "fails",
    "failing",
    "failed",
    "broken",
    "flaky",
    "issue",
    "issues",
    "problem",
    "problems",
    "platform",
    "platforms",
    "windows",
    "linux",
    "macos",
    "unix",
    "test",
    "tests",
    "scenario",
    "scenarios",
    "run",
    "runs",
    "running",
    "cause",
    "causes",
    "because",
    "unknown",
    "undiagnosed",
    "unclear",
    "why",
    "something",
    "somehow",
    "currently",
    "still",
    "well",
    "properly",
    "correctly",
    "right",
    "and",
    "or",
    "but",
    "so",
    "with",
    "as",
    "under",
    "can't",
    "cannot",
    "won't",
    "isn't",
    "aren't",
    "has",
    "have",
    "had",
    "now",
    "skip",
    "skipped",
    "skips",
    "supported",
    "unsupported",
    "support",
    "same",
    "different",
    "differently",
    "behaves",
];

static CFG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#(!?)\[\s*cfg(_attr)?\s*\(").expect("CFG"));
static ASSERTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(debug_)?assert\w*!|\b(panic|unreachable|unimplemented)!|\.(guard|finish)\s*\(|#\[\s*(tokio::|gpui::)?test\b")
        .expect("ASSERTS")
});
static CHECKS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(debug_)?assert\w*!|\.(guard|finish)\s*\(").expect("CHECKS"));
static FINISH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.finish\s*\(\s*\)").expect("FINISH"));
static CFG_MACRO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bcfg!\s*\(").expect("CFG_MACRO"));
static BRANCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(if|match)\b").expect("BRANCH"));
static RETURN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\breturn\b").expect("RETURN"));
static TEST_FN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#\[\s*(tokio::|gpui::)?test\b").expect("TEST_FN"));
static VAGUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(not yet ported|not ported|not yet|for now|wip|unix[- ]only|posix[- ]only|same as|undiagnosed|for some reason|tbd|no idea|cause (is )?(unknown|unclear)|unknown (cause|reason|failure))\b|^(as \S+|unknown)$|(?-i:\b(TODO|FIXME|XXX)\b)|(?i:\b(todo|fixme)\s*:)",
    )
    .expect("VAGUE")
});

#[derive(Debug, PartialEq)]
enum Pred {
    Leaf(String, Option<String>),
    Not(Box<Pred>),
    All(Vec<Pred>),
    Any(Vec<Pred>),
}

fn tokens(text: &str) -> Vec<String> {
    Regex::new(r#""[^"]*"|[A-Za-z_][A-Za-z0-9_]*|[(),=]"#)
        .expect("tokens")
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

fn parse(text: &str) -> Option<Pred> {
    let tokens = tokens(text);
    let (pred, rest) = parse_at(&tokens)?;
    rest.is_empty().then_some(pred)
}

// WHY: `cfg_attr(p, ignore)` skips the test where `p` holds; `cfg_attr(p, test)` keeps it only there.
fn parse_attr(text: &str) -> Option<[bool; 3]> {
    let tokens = tokens(text);
    let (pred, rest) = parse_at(&tokens)?;
    let has = |word: &str| rest.iter().any(|t| t == word);
    let on = PLATFORMS.map(|os| holds(&pred, os));
    match () {
        _ if has("ignore") => Some(on.map(|o| !o)),
        _ if has("test") => Some(on),
        _ => None,
    }
}

fn parse_at(tokens: &[String]) -> Option<(Pred, &[String])> {
    let (head, rest) = tokens.split_first()?;
    match (head.as_str(), rest.first().map(String::as_str)) {
        ("not" | "all" | "any", Some("(")) => {
            let (mut items, mut rest) = (Vec::new(), &rest[1..]);
            while rest.first().map(String::as_str) != Some(")") {
                let (item, next) = parse_at(rest)?;
                items.push(item);
                rest = match next.first().map(String::as_str) {
                    Some(",") => &next[1..],
                    _ => next,
                };
            }
            let rest = &rest[1..];
            match head.as_str() {
                "not" if items.len() == 1 => Some((Pred::Not(Box::new(items.remove(0))), rest)),
                "all" => Some((Pred::All(items), rest)),
                "any" => Some((Pred::Any(items), rest)),
                _ => None,
            }
        }
        (key, Some("=")) => {
            let value = rest.get(1)?.trim_matches('"').to_string();
            Some((Pred::Leaf(key.to_string(), Some(value)), &rest[2..]))
        }
        (key, _) => Some((Pred::Leaf(key.to_string(), None), rest)),
    }
}

// WHY: a leaf that names no platform (a feature, `test`) is taken as set, so only platform leaves split the result.
fn holds(pred: &Pred, os: &str) -> bool {
    match pred {
        Pred::Leaf(key, None) if key == "unix" => os != "windows",
        Pred::Leaf(key, None) if key == "windows" => os == "windows",
        Pred::Leaf(key, Some(v)) if key == "target_os" => os == v,
        Pred::Leaf(key, Some(v)) if key == "target_family" => (os == "windows") == (v == "windows"),
        Pred::Leaf(key, Some(v)) if key == "target_env" => match os {
            "linux" => v == "gnu" || v == "musl",
            "macos" => v.is_empty(),
            _ => v == "msvc",
        },
        Pred::Leaf(key, Some(v)) if key == "target_vendor" => match os {
            "linux" => v == "unknown",
            "macos" => v == "apple",
            _ => v == "pc",
        },
        Pred::Leaf(key, Some(v)) if key == "target_arch" => match os {
            "macos" => v == "aarch64",
            _ => v == "x86_64",
        },
        Pred::Leaf(..) => true,
        Pred::Not(p) => !holds(p, os),
        Pred::All(ps) => ps.iter().all(|p| holds(p, os)),
        Pred::Any(ps) => ps.iter().any(|p| holds(p, os)),
    }
}

struct Gate {
    inner: bool,
    line: usize,
    attr: usize,
    run: usize,
    end: usize,
    on: [bool; 3],
    attr_only: bool,
    reason: Option<String>,
}

impl Gate {
    fn off(&self) -> Vec<&'static str> {
        PLATFORMS
            .iter()
            .zip(self.on)
            .filter(|(_, on)| !on)
            .map(|(p, _)| *p)
            .collect()
    }
}

fn close_of(code: &[u8], open: usize) -> usize {
    let (open_c, close_c) = match code[open] {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        _ => (b'{', b'}'),
    };
    let mut depth = 0usize;
    for (i, &c) in code.iter().enumerate().skip(open) {
        if c == open_c {
            depth += 1;
        } else if c == close_c {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    code.len()
}

fn skip_space(code: &[u8], mut at: usize) -> usize {
    while at < code.len() && code[at].is_ascii_whitespace() {
        at += 1;
    }
    at
}

fn item_end(code: &[u8], at: usize) -> usize {
    let mut at = skip_space(code, at);
    while code.get(at) == Some(&b'#') && code.get(at + 1) == Some(&b'[') {
        at = skip_space(code, close_of(code, at + 1) + 1);
    }
    let text = std::str::from_utf8(&code[at..]).unwrap_or("");
    let to_semicolon = ["let ", "use ", "pub use ", "const ", "static ", "type "]
        .iter()
        .any(|k| text.starts_with(k));
    let mut depth = 0i32;
    let mut i = at;
    while i < code.len() {
        match code[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' if depth == 0 => return i,
            b')' | b']' => depth -= 1,
            b'}' if depth == 0 => return i,
            b'}' => {
                depth -= 1;
                let next = skip_space(code, i + 1);
                let continues = code[next..].starts_with(b"else") || code.get(next) == Some(&b'.');
                if depth == 0 && !to_semicolon && !continues {
                    return i + 1;
                }
            }
            b';' | b',' if depth == 0 => return i + 1,
            _ => {}
        }
        i += 1;
    }
    code.len()
}

fn line_of(src: &str, at: usize) -> usize {
    src[..at].matches('\n').count() + 1
}

fn reason(lines: &[&str], line: usize) -> Option<String> {
    let marked = |text: &str| {
        text.find("// windows:")
            .map(|at| text[at + "// windows:".len()..].trim().to_string())
    };
    marked(lines[line - 1]).or_else(|| {
        let above: Vec<&str> = lines[..line - 1]
            .iter()
            .rev()
            .map(|l| l.trim())
            .take_while(|l| l.starts_with("//") || l.starts_with("#["))
            .filter(|l| l.starts_with("//"))
            .collect();
        let start = above.iter().position(|l| l.starts_with("// windows:"))?;
        let block: Vec<&str> = above[..=start]
            .iter()
            .rev()
            .map(|l| l.trim_start_matches('/').trim())
            .collect();
        Some(
            block
                .join(" ")
                .trim_start_matches("windows:")
                .trim()
                .to_string(),
        )
    })
}

fn vague(reason: &str) -> Option<&'static str> {
    match () {
        _ if reason.split_whitespace().count() < MIN_WORDS => {
            Some("is too short to name its blocker")
        }
        _ if VAGUE.is_match(reason) => Some("is vague"),
        _ if content_words(reason) < MIN_CONTENT_WORDS => Some("is filler"),
        _ => None,
    }
}

fn content_words(reason: &str) -> usize {
    reason
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '_'))
        .map(str::to_lowercase)
        .filter(|w| !w.is_empty() && !FILLER.contains(&w.as_str()))
        .count()
}

fn splits(code: &str, at: usize) -> bool {
    let open = at + code[at..].find('(').unwrap_or(0);
    let close = close_of(code.as_bytes(), open);
    parse(&code[open + 1..close]).is_some_and(|pred| {
        let on = PLATFORMS.map(|os| holds(&pred, os));
        on.iter().any(|&o| o != on[0])
    })
}

fn block_open(code: &[u8], from: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (i, &c) in code.iter().enumerate().skip(from) {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b'{' if depth == 0 => return Some(i),
            b';' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

// WHY: an `if`/`match` on a platform-splitting `cfg!` whose arms `return` ends the test early there, however the condition nests.
fn early_returns(code: &str) -> Vec<usize> {
    let bytes = code.as_bytes();
    BRANCH
        .find_iter(code)
        .filter_map(|m| {
            let open = block_open(bytes, m.end())?;
            let condition = &code[m.end()..open];
            CFG_MACRO
                .find_iter(condition)
                .any(|c| splits(code, m.end() + c.start()))
                .then_some((m.start(), open))
        })
        .filter(|&(_, open)| {
            let mut close = close_of(bytes, open);
            loop {
                let next = skip_space(bytes, close + 1);
                if !code[next..].starts_with("else") {
                    break;
                }
                match block_open(bytes, next + 4) {
                    Some(o) => close = close_of(bytes, o),
                    None => break,
                }
            }
            RETURN.is_match(&code[open..close.min(code.len())])
        })
        .map(|(start, _)| start)
        .collect()
}

fn run_start(code: &[u8], attr: usize) -> usize {
    let before = code[..attr].iter().rposition(|c| !c.is_ascii_whitespace());
    let open = before.filter(|&at| code[at] == b']').and_then(|close| {
        let mut depth = 0usize;
        (0..=close).rev().find(|&i| {
            match code[i] {
                b']' => depth += 1,
                b'[' => depth -= 1,
                _ => {}
            }
            depth == 0
        })
    });
    match open.filter(|&at| at > 0 && code[at - 1] == b'#') {
        Some(at) => run_start(code, at - 1),
        None => attr,
    }
}

fn gates(src: &str, code: &str) -> Vec<Gate> {
    let lines: Vec<&str> = src.lines().collect();
    let bytes = code.as_bytes();
    CFG.captures_iter(code)
        .filter_map(|c| {
            let whole = c.get(0)?;
            let open = whole.end() - 1;
            let close = close_of(bytes, open);
            let attr_only = c.get(2).is_some();
            let on = match attr_only {
                true => parse_attr(&src[open + 1..close])?,
                false => {
                    parse(&src[open + 1..close]).map(|pred| PLATFORMS.map(|os| holds(&pred, os)))?
                }
            };
            if on.iter().all(|&o| o == on[0]) {
                return None;
            }
            let inner = !c[1].is_empty() && !attr_only;
            let attr_close = close_of(bytes, whole.start() + 1 + usize::from(!c[1].is_empty()));
            let line = line_of(src, whole.start());
            Some(Gate {
                inner,
                line,
                attr: whole.start(),
                run: run_start(bytes, whole.start()),
                end: if inner {
                    code.len()
                } else {
                    item_end(bytes, attr_close + 1)
                },
                on,
                attr_only,
                reason: reason(&lines, line),
            })
        })
        .collect()
}

fn paired(gate: &Gate, all: &[Gate], code: &str) -> bool {
    let adjacent = |a: &Gate, b: &Gate| a.end <= b.attr && code[a.end..b.attr].trim().is_empty();
    all.iter()
        .filter(|other| !other.inner && !other.attr_only)
        .filter(|other| adjacent(gate, other) || adjacent(other, gate))
        .any(|other| (0..3).all(|i| gate.on[i] || other.on[i]))
}

fn on_platform(code: &str, gates: &[Gate], os: usize) -> String {
    gates
        .iter()
        .filter(|g| !g.inner && !g.on[os])
        .fold(code.to_string(), |mut text, g| {
            text.replace_range(g.run..g.end, &" ".repeat(g.end - g.run));
            text
        })
}

static FN_HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(pub(\([^)]*\))?\s+)?(const\s+)?(async\s+)?(unsafe\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)",
    )
    .expect("FN_HEAD")
});

fn item_text<'a>(code: &'a str, g: &Gate) -> &'a str {
    let bytes = code.as_bytes();
    let mut at = g.attr;
    while code[at..].starts_with('#') {
        let open = at + code[at..].find('[').unwrap_or(0);
        at = skip_space(bytes, close_of(bytes, open) + 1);
    }
    &code[at.min(g.end)..g.end]
}

// WHY: a gated helper fn compiles only where its callers' gates allow, so the gate that drops its assertions is the caller's.
fn helper(code: &str, g: &Gate) -> Option<String> {
    (!g.inner && !g.attr_only && !TEST_FN.is_match(&code[g.attr..g.end]))
        .then(|| FN_HEAD.captures(item_text(code, g)))
        .flatten()
        .map(|c| c[6].to_string())
}

struct File {
    name: String,
    src: String,
    code: String,
    gates: Vec<Gate>,
}

impl File {
    fn read(name: String, src: String) -> Self {
        let code = blank_rust(&src, true);
        let gates = gates(&src, &code);
        File {
            name,
            src,
            code,
            gates,
        }
    }

    fn asserting_helpers(&self) -> impl Iterator<Item = String> + '_ {
        self.gates
            .iter()
            .filter(|g| ASSERTS.is_match(&self.code[g.attr..g.end]))
            .filter_map(|g| helper(&self.code, g))
    }
}

fn calls_helper(calls: Option<&Regex>, text: &str) -> bool {
    calls.is_some_and(|c| c.captures_iter(text).any(|m| m.get(2).is_none()))
}

// WHY: a twin of an asserting helper must check something too, or its platform runs the test with nothing asserted.
fn hollow_twin(f: &File, g: &Gate, calls: Option<&Regex>) -> bool {
    let checks = |g: &Gate| {
        let text = &f.code[g.attr..g.end];
        CHECKS.is_match(text) || calls_helper(calls, text)
    };
    helper(&f.code, g).is_some_and(|name| {
        let twins: Vec<&Gate> = f
            .gates
            .iter()
            .filter(|t| helper(&f.code, t).as_deref() == Some(name.as_str()))
            .collect();
        !checks(g) && twins.len() > 1 && twins.iter().any(|t| checks(t))
    })
}

fn problems(f: &File, calls: Option<&Regex>, scenario: bool) -> Vec<String> {
    let (file, src, code, gates) = (f.name.as_str(), f.src.as_str(), f.code.as_str(), &f.gates);
    let asserts = |text: &str| ASSERTS.is_match(text) || calls_helper(calls, text);
    let at = |line: usize, what: String| format!("{file}:{line}: {what}");
    let reasons = gates.iter().filter_map(|g| {
        let item = item_text(code, g);
        let module = item.starts_with("mod ") || item.starts_with("pub mod ");
        let needed = g.inner
            || module
            || g.attr_only
            || hollow_twin(f, g, calls)
            || (helper(code, g).is_none() && asserts(&code[g.attr..g.end]) && !paired(g, gates, code));
        match (&g.reason, needed) {
            (Some(r), _) => vague(r).map(|why| at(g.line, format!("the gate's reason `{r}` {why}: say what blocks {}", g.off().join(" and ")))),
            (None, true) if g.inner || module => Some(at(g.line, "a scenario gate needs a `// windows: <blocker>` reason naming what fails there".into())),
            (None, true) if hollow_twin(f, g, calls) => Some(at(g.line, format!("this twin of an asserting helper checks nothing on {}: make it assert, or give a `// windows: <blocker>` reason", PLATFORMS.iter().zip(g.on).filter(|(_, on)| *on).map(|(p, _)| *p).collect::<Vec<_>>().join(" and ")))),
            (None, true) if g.attr_only => Some(at(g.line, format!("this `cfg_attr` skips the test on {}: give it a `// windows: <blocker>` reason", g.off().join(" and ")))),
            (None, true) => Some(at(g.line, format!("this gate drops assertions on {} with no counterpart there: pair it with a gated item that asserts, or give a `// windows: <blocker>` reason", g.off().join(" and ")))),
            (None, false) => None,
        }
    });
    let file_on = gates.iter().filter(|g| g.inner).fold([true; 3], |acc, g| {
        [acc[0] && g.on[0], acc[1] && g.on[1], acc[2] && g.on[2]]
    });
    let hollow = (0..3).filter(|&os| scenario && file_on[os]).filter_map(|os| {
        let text = on_platform(code, gates, os);
        let tests = TEST_FN.is_match(&text) || !TEST_FN.is_match(code);
        let asserts = asserts(&text) || !asserts(code);
        let finishes = FINISH.is_match(&text) || !FINISH.is_match(code);
        (!(tests && asserts && finishes)).then(|| {
            at(1, format!("its item-level gates leave {} with no test or assertion: gate the scenario with a `// windows:` reason instead", PLATFORMS[os]))
        })
    });
    let gated_returns = gates
        .iter()
        .filter(|g| {
            !g.inner
                && RETURN
                    .find(item_text(code, g))
                    .is_some_and(|m| m.start() == 0)
        })
        .map(|g| g.attr);
    let early = early_returns(code)
        .into_iter()
        .chain(gated_returns)
        .map(|start| at(line_of(src, start), "a platform-gated early return skips the rest of the test on one platform: gate the items instead".into()));
    reasons.chain(hollow).chain(early).collect()
}

fn rust_files(dir: &Path) -> Result<Vec<std::path::PathBuf>> {
    std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .map(|p| match p.is_dir() {
            true => rust_files(&p),
            false => Ok(p
                .extension()
                .is_some_and(|e| e == "rs")
                .then_some(p)
                .into_iter()
                .collect()),
        })
        .collect::<Result<Vec<_>>>()
        .map(|nested| nested.into_iter().flatten().collect())
}

pub fn check(root: &Path) -> Result<()> {
    let mut files = ROOTS
        .iter()
        .map(|dir| rust_files(&root.join(dir)))
        .collect::<Result<Vec<_>>>()?
        .concat();
    files.sort();
    let read: Vec<File> = files
        .iter()
        .map(|path| {
            let name = path
                .strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            std::fs::read_to_string(path)
                .with_context(|| format!("reading {name}"))
                .map(|src| File::read(name, src))
        })
        .collect::<Result<_>>()?;
    let helpers: Vec<String> = read.iter().flat_map(File::asserting_helpers).collect();
    let calls = (!helpers.is_empty())
        .then(|| {
            Regex::new(&format!(
                r"(^|[^A-Za-z0-9_])(fn\s+)?({})\s*\(",
                helpers.join("|")
            ))
        })
        .transpose()?;
    let found: Vec<String> = read
        .iter()
        .flat_map(|f| problems(f, calls.as_ref(), f.name.starts_with(ROOTS[0])))
        .collect();
    if !found.is_empty() {
        bail!("platform-gates:\n  {}", found.join("\n  "));
    }
    println!(
        "platform-gates: {} E2E files, every gate names its blocker",
        files.len()
    );
    Ok(())
}
