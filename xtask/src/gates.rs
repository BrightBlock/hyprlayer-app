use crate::unit_tests::blank_rust;
use anyhow::{Context, Result, bail};
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

const TESTS: &str = "crates/hyprlayer-e2e/tests";
const PLATFORMS: [&str; 3] = ["linux", "macos", "windows"];
const MIN_WORDS: usize = 4;

static CFG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#(!?)\[\s*cfg\s*\(").expect("CFG"));
static ASSERTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(assert|assert_eq|assert_ne|panic)!|\.guard\s*\(|#\[\s*(tokio::|gpui::)?test\b")
        .expect("ASSERTS")
});
static TEST_FN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#\[\s*(tokio::|gpui::)?test\b").expect("TEST_FN"));
static EARLY_RETURN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"if\s+!?\s*cfg!\s*\([^)]*\)\s*\{\s*return\b").expect("EARLY_RETURN")
});
static VAGUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(not yet ported|not ported|not yet|todo|fixme|for now|wip|unix[- ]only|posix[- ]only|same as)\b|^as \S+$",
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

fn parse(text: &str) -> Option<Pred> {
    let tokens: Vec<String> = Regex::new(r#""[^"]*"|[A-Za-z_][A-Za-z0-9_]*|[(),=]"#)
        .expect("tokens")
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect();
    let (pred, rest) = parse_at(&tokens)?;
    rest.is_empty().then_some(pred)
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
    end: usize,
    on: [bool; 3],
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
        _ => None,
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
            let pred = parse(&src[open + 1..close])?;
            let on = PLATFORMS.map(|os| holds(&pred, os));
            if on.iter().all(|&o| o == on[0]) {
                return None;
            }
            let inner = !c[1].is_empty();
            let attr_close = close_of(bytes, whole.start() + 1 + usize::from(inner));
            let line = line_of(src, whole.start());
            Some(Gate {
                inner,
                line,
                attr: whole.start(),
                end: if inner {
                    code.len()
                } else {
                    item_end(bytes, attr_close + 1)
                },
                on,
                reason: reason(&lines, line),
            })
        })
        .collect()
}

fn paired(gate: &Gate, all: &[Gate], code: &str) -> bool {
    let adjacent = |a: &Gate, b: &Gate| a.end <= b.attr && code[a.end..b.attr].trim().is_empty();
    all.iter()
        .filter(|other| !other.inner && (adjacent(gate, other) || adjacent(other, gate)))
        .any(|other| (0..3).all(|i| gate.on[i] || other.on[i]))
}

fn on_platform(code: &str, gates: &[Gate], os: usize) -> String {
    gates
        .iter()
        .filter(|g| !g.inner && !g.on[os])
        .fold(code.to_string(), |mut text, g| {
            text.replace_range(g.attr..g.end, &" ".repeat(g.end - g.attr));
            text
        })
}

fn problems(file: &str, src: &str) -> Vec<String> {
    let code = blank_rust(src, true);
    let gates = gates(src, &code);
    let at = |line: usize, what: String| format!("{file}:{line}: {what}");
    let reasons = gates.iter().filter_map(|g| {
        let item = code[g.attr..g.end].split_once(']').map_or("", |(_, rest)| rest.trim_start());
        let module = item.starts_with("mod ") || item.starts_with("pub mod ");
        let needed = g.inner
            || module
            || (ASSERTS.is_match(&code[g.attr..g.end]) && !paired(g, &gates, &code));
        match (&g.reason, needed) {
            (Some(r), _) => vague(r).map(|why| at(g.line, format!("the gate's reason `{r}` {why}: say what blocks {}", g.off().join(" and ")))),
            (None, true) if g.inner || module => Some(at(g.line, "a scenario gate needs a `// windows: <blocker>` reason naming what fails there".into())),
            (None, true) => Some(at(g.line, format!("this gate drops assertions on {} with no counterpart there: pair it with a gated item that asserts, or give a `// windows: <blocker>` reason", g.off().join(" and ")))),
            (None, false) => None,
        }
    });
    let file_on = gates.iter().filter(|g| g.inner).fold([true; 3], |acc, g| {
        [acc[0] && g.on[0], acc[1] && g.on[1], acc[2] && g.on[2]]
    });
    let hollow = (0..3).filter(|&os| file_on[os]).filter_map(|os| {
        let text = on_platform(&code, &gates, os);
        let tests = TEST_FN.find_iter(&text).count() > 0 || TEST_FN.find_iter(&code).count() == 0;
        let asserts = ASSERTS.is_match(&text) || !ASSERTS.is_match(&code);
        (!(tests && asserts)).then(|| {
            at(1, format!("its item-level gates leave {} with no test or assertion: gate the scenario with a `// windows:` reason instead", PLATFORMS[os]))
        })
    });
    let early = EARLY_RETURN
        .find_iter(&code)
        .map(|m| at(line_of(src, m.start()), "a `cfg!` early return skips the rest of the test on one platform: gate the items instead".into()));
    reasons.chain(hollow).chain(early).collect()
}

pub fn check(root: &Path) -> Result<()> {
    let dir = root.join(TESTS);
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .with_context(|| format!("reading {TESTS}"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .collect();
    files.sort();
    let found: Vec<String> = files
        .iter()
        .map(|path| {
            let name = format!(
                "{TESTS}/{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            );
            std::fs::read_to_string(path)
                .with_context(|| format!("reading {name}"))
                .map(|src| problems(&name, &src))
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    if !found.is_empty() {
        bail!("platform-gates:\n  {}", found.join("\n  "));
    }
    println!(
        "platform-gates: {} scenario files, every gate names its blocker",
        files.len()
    );
    Ok(())
}
