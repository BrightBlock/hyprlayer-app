//! Fails on any unit or crate test: proof lives in hyprlayer-e2e's scenarios, the verify skills and the TLA+
//! models. Only crates/hyprlayer-e2e/tests/ (the scenarios) and third-party vendor/ may hold tests; everything
//! else, the e2e crate's own src/ included, may not.

use anyhow::{bail, Context, Result};
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

const E2E_MANIFEST: &str = "crates/hyprlayer-e2e/Cargo.toml";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static TEST_PATH: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    vec![
        (re(r"(^|/)(tests|__tests__|benches)/"), "a test dir"),
        (re(r"(^|/)test/[^/]*\.[cm]?[jt]sx?$"), "a test dir"),
        (re(r"\.(test|spec)\.[A-Za-z0-9]+$"), "a unit test file"),
        (re(r"_test\.[cm]?[jt]sx?$"), "a unit test file"),
        (re(r"(^|/)test_[^/]*\.py$|_test\.py$"), "a unit test file"),
        (
            re(r"(^|/)(vitest|jest)\.(config|workspace)\.[A-Za-z0-9.]+$"),
            "a test runner config",
        ),
    ]
});

/// Attributes whose last path segment is one of these are tests, however the path is spelled.
const TEST_ATTRS: [&str; 7] = [
    "test",
    "bench",
    "rstest",
    "test_case",
    "test_matrix",
    "quickcheck",
    "wasm_bindgen_test",
];

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Rust source with comments and string, byte-string, C-string (`c"…"`, `cr"…"`) and char literals blanked,
/// each blanked char replaced by as many spaces as it has bytes, so byte offsets and lines map back to the source.
fn strip_rust(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let blank = |out: &mut String, text: &str| {
        text.chars().for_each(|c| match c {
            '\n' => out.push('\n'),
            c => (0..c.len_utf8()).for_each(|_| out.push(' ')),
        })
    };
    let at = |i: usize| bytes.get(i).copied().unwrap_or(0);
    let mut i = 0;
    while i < bytes.len() {
        let rest = &src[i..];
        // A raw string: an optional b or c, then r, hashes and a quote. Nothing inside it escapes.
        let raw = {
            let prefix = usize::from(matches!(at(i), b'b' | b'c'));
            let hashes = (i + prefix + 1..).take_while(|&j| at(j) == b'#').count();
            (at(i + prefix) == b'r'
                && at(i + prefix + 1 + hashes) == b'"'
                && (i == 0 || !is_ident(at(i - 1) as char)))
            .then_some((prefix, hashes))
        };
        if rest.starts_with("//") {
            let stop = rest.find('\n').map_or(src.len(), |n| i + n);
            blank(&mut out, &src[i..stop]);
            i = stop;
        } else if rest.starts_with("/*") {
            let (mut depth, mut j) = (0usize, i);
            loop {
                if src[j..].starts_with("/*") {
                    depth += 1;
                    j += 2;
                } else if src[j..].starts_with("*/") {
                    depth -= 1;
                    j += 2;
                } else {
                    j += src[j..].chars().next().map_or(1, char::len_utf8);
                }
                if depth == 0 || j >= src.len() {
                    break;
                }
            }
            let j = j.min(src.len());
            blank(&mut out, &src[i..j]);
            i = j;
        } else if let Some((prefix, hashes)) = raw {
            let open = prefix + 2 + hashes;
            let close = format!("\"{}", "#".repeat(hashes));
            let stop = src[i + open..]
                .find(&close)
                .map_or(src.len(), |n| i + open + n + close.len());
            blank(&mut out, &src[i..stop]);
            i = stop;
        } else if at(i) == b'"'
            || (matches!(at(i), b'b' | b'c')
                && at(i + 1) == b'"'
                && (i == 0 || !is_ident(at(i - 1) as char)))
        {
            let open = if at(i) == b'"' { 1 } else { 2 };
            let mut j = i + open;
            while j < bytes.len() && at(j) != b'"' {
                j += if at(j) == b'\\' { 2 } else { 1 };
            }
            let stop = (j + 1).min(src.len());
            let stop = (stop..=src.len())
                .find(|&k| src.is_char_boundary(k))
                .unwrap_or(src.len());
            blank(&mut out, &src[i..stop]);
            i = stop;
        } else if let Some(len) = char_literal(rest) {
            blank(&mut out, &rest[..len]);
            i += len;
        } else if rest.starts_with(is_ident_start) {
            let len = rest
                .char_indices()
                .find(|&(_, c)| !is_ident(c))
                .map_or(rest.len(), |(n, _)| n);
            out.push_str(&rest[..len]);
            i += len;
        } else {
            let c = rest.chars().next().expect("not at the end");
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// The byte length of the char literal `rest` starts with, if it does: `'a'`, `b'\n'`, `'\u{1F600}'`.
fn char_literal(rest: &str) -> Option<usize> {
    static CHAR: LazyLock<Regex> =
        LazyLock::new(|| re(r"^b?'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'"));
    match rest.as_bytes().first() {
        Some(b'\'') | Some(b'b') => CHAR.find(rest).map(|m| m.end()),
        _ => None,
    }
}

/// The text between the opening bracket at byte `open` and its balanced close.
fn balanced(text: &str, open: usize, l: u8, r: u8) -> &str {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        if b == l {
            depth += 1;
        } else if b == r {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return &text[open + 1..i];
            }
        }
    }
    &text[open + 1..]
}

/// Whether `body` holds the word `word`, where a word is a run of `chars` (with an optional `r#`) not preceded
/// by one of them or by `#`.
fn has_word(body: &str, words: &[&str], dash: bool) -> bool {
    static PLAIN: LazyLock<Regex> = LazyLock::new(|| re(r"(?:r#)?[A-Za-z0-9_]+"));
    static DASHED: LazyLock<Regex> = LazyLock::new(|| re(r"(?:r#)?[A-Za-z0-9_-]+"));
    let tokens = if dash { &*DASHED } else { &*PLAIN };
    tokens.find_iter(body).any(|m| {
        let before = body[..m.start()].chars().next_back();
        !matches!(before, Some('#')) && words.contains(&m.as_str().trim_start_matches("r#"))
    })
}

fn rust_failures(src: &str) -> Vec<(usize, String)> {
    static ATTR: LazyLock<Regex> = LazyLock::new(|| re(r"#\s*!?\s*\["));
    static ATTR_PATH: LazyLock<Regex> = LazyLock::new(|| {
        re(r"^\s*((?:::\s*)?(?:r#)?[A-Za-z0-9_]+(?:\s*::\s*(?:r#)?[A-Za-z0-9_]+)*)")
    });
    static CFG: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)cfg(?:_attr)?\s*!?\s*\("));
    static CFG_SELECT: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)cfg_select\s*!\s*[{(\[]"));
    static USE: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)use(?-u:\b)([^;]*);"));
    static MACROS: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)(?:proptest|quickcheck)\s*!"));
    static PATH_VALUE: LazyLock<Regex> = LazyLock::new(|| re(r#"^\s*path\s*=\s*"([^"]*)""#));
    let text = strip_rust(src);
    let line_of = |at: usize| text[..at].matches('\n').count() + 1;
    let mut found = Vec::new();
    for m in ATTR.find_iter(&text) {
        let open = m.end() - 1;
        let body = balanced(&text, open, b'[', b']');
        let last = ATTR_PATH.captures(body).and_then(|c| {
            c[1].split("::")
                .map(|s| s.trim().trim_start_matches("r#"))
                .filter(|s| !s.is_empty())
                .last()
                .map(str::to_string)
        });
        match last.as_deref() {
            Some(name) if TEST_ATTRS.contains(&name) => {
                found.push((line_of(m.start()), format!("a #[{name}] attribute")))
            }
            // A module read from a file this check never opens would hide its tests. The value is a string,
            // which strip_rust blanked, so it comes from the source at the same offsets.
            Some("path") => {
                let original = &src[open + 1..open + 1 + body.len()];
                let target = PATH_VALUE.captures(original).map(|c| c[1].to_string());
                if !target.as_deref().is_some_and(|t| t.ends_with(".rs")) {
                    found.push((line_of(m.start()), "a #[path] to a non-.rs file".into()));
                }
            }
            _ => {}
        }
    }
    for m in CFG.find_iter(&text) {
        if has_word(balanced(&text, m.end() - 1, b'(', b')'), &["test"], true) {
            found.push((line_of(m.start()), "a cfg on test".into()));
        }
    }
    for m in CFG_SELECT.find_iter(&text) {
        let open = m.end() - 1;
        let (l, r) = match text.as_bytes()[open] {
            b'{' => (b'{', b'}'),
            b'(' => (b'(', b')'),
            _ => (b'[', b']'),
        };
        if has_word(balanced(&text, open, l, r), &["test"], true) {
            found.push((line_of(m.start()), "a cfg on test".into()));
        }
    }
    for c in USE.captures_iter(&text) {
        if has_word(&c[1], &["test", "rstest", "test_case"], false) {
            let at = c.get(0).expect("the whole match").start();
            found.push((line_of(at), "a use of a test attribute".into()));
        }
    }
    for m in MACROS.find_iter(&text) {
        found.push((line_of(m.start()), "a property-test macro".into()));
    }
    found.sort();
    found
}

/// Each `[section]` of a Cargo.toml, by header, with the body under it.
fn toml_sections(src: &str) -> Vec<(String, String)> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^(\[\[?[^\]\n]+\]\]?)[ \t]*$"));
    let heads: Vec<_> = HEADER.captures_iter(src).collect();
    heads
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let whole = c.get(0).expect("the whole match");
            let end = heads
                .get(i + 1)
                .map_or(src.len(), |n| n.get(0).expect("the whole match").start());
            (c[1].trim().to_string(), src[whole.end()..end].to_string())
        })
        .collect()
}

fn manifest_failures(file: &str, src: &str, tracked: &HashSet<&str>) -> Vec<&'static str> {
    static TARGET: LazyLock<Regex> = LazyLock::new(|| re(r"^\[\[(test|bench)\]\]$"));
    // A trailing comment is still doctest = false.
    static NO_DOCTEST: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?m)^\s*doctest\s*=\s*false\s*(?:#.*)?$"));
    static HARNESS: LazyLock<Regex> = LazyLock::new(|| re(r"(?-u:\b)harness\s*="));
    let sections = toml_sections(src);
    let e2e = file == E2E_MANIFEST;
    let dir = Path::new(file).parent().map_or(String::new(), |d| {
        let d = d.to_string_lossy();
        if d.is_empty() {
            String::new()
        } else {
            format!("{d}/")
        }
    });
    let lib = sections.iter().find(|(h, _)| h == "[lib]");
    let has_lib = lib.is_some() || tracked.contains(format!("{dir}src/lib.rs").as_str());
    [
        (
            !e2e && sections.iter().any(|(h, _)| TARGET.is_match(h)),
            "a [[test]] or [[bench]] target",
        ),
        (
            has_lib && !lib.is_some_and(|(_, body)| NO_DOCTEST.is_match(body)),
            "a lib without doctest = false",
        ),
        (
            !e2e && sections.iter().any(|(_, body)| HARNESS.is_match(body)),
            "a test harness setting",
        ),
    ]
    .into_iter()
    .filter_map(|(hit, what)| hit.then_some(what))
    .collect()
}

fn package_failures(src: &str) -> Result<Vec<String>> {
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| re(r"^test(:|$)"));
    static DEP: LazyLock<Regex> = LazyLock::new(|| {
        re(r"^(vitest|jest|@vitest/.*|@jest/.*|@testing-library/.*|jsdom|happy-dom)$")
    });
    let pkg: serde_json::Value = serde_json::from_str(src)?;
    let keys = |field: &str| -> Vec<String> {
        pkg[field]
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let script = keys("scripts")
        .iter()
        .any(|k| SCRIPT.is_match(k))
        .then(|| "a test script".to_string());
    let mut deps = keys("dependencies");
    deps.extend(keys("devDependencies"));
    deps.dedup();
    Ok(script
        .into_iter()
        .chain(
            deps.into_iter()
                .filter(|d| DEP.is_match(d))
                .map(|d| format!("a {d} dependency")),
        )
        .collect())
}

/// Every unit or crate test in `files`, as `<file>[:<line>]: <what>`.
pub fn failures(root: &Path, files: &[&str]) -> Vec<String> {
    static VITE: LazyLock<Regex> = LazyLock::new(|| re(r"(^|/)vite\.config\.[cm]?[jt]s$"));
    static VITE_TEST: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*test\s*:"));
    let tracked: HashSet<&str> = files.iter().copied().collect();
    files
        .iter()
        .filter(|f| !f.starts_with("crates/hyprlayer-e2e/tests/") && !f.starts_with("vendor/"))
        .flat_map(|&file| {
            let by_path = TEST_PATH
                .iter()
                .filter(|(re, _)| re.is_match(file))
                .map(|(_, what)| format!("{file}: {what}"));
            let read = || std::fs::read_to_string(root.join(file)).ok();
            let by_content: Vec<String> = if file.ends_with(".rs") {
                read().map_or_else(Vec::new, |src| {
                    rust_failures(&src)
                        .into_iter()
                        .map(|(line, what)| format!("{file}:{line}: {what}"))
                        .collect()
                })
            } else if file == "Cargo.toml" || file.ends_with("/Cargo.toml") {
                read().map_or_else(Vec::new, |src| {
                    manifest_failures(file, &src, &tracked)
                        .into_iter()
                        .map(|what| format!("{file}: {what}"))
                        .collect()
                })
            } else if file == "package.json" || file.ends_with("/package.json") {
                read().map_or_else(Vec::new, |src| match package_failures(&src) {
                    Ok(hits) => hits.into_iter().map(|w| format!("{file}: {w}")).collect(),
                    Err(e) => vec![format!("{file}: not JSON ({e})")],
                })
            } else if VITE.is_match(file) {
                read()
                    .filter(|src| VITE_TEST.is_match(src))
                    .map(|_| vec![format!("{file}: a test block")])
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            by_path.chain(by_content).collect::<Vec<_>>()
        })
        .collect()
}

/// The check over git's tracked and unignored files.
pub fn check(root: &Path) -> Result<()> {
    let listed = std::process::Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .context("running git ls-files")?;
    if !listed.status.success() {
        bail!("git ls-files failed in {}", root.display());
    }
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    let mut files: Vec<&str> = listed.split('\0').filter(|f| !f.is_empty()).collect();
    files.dedup();
    let hits = failures(root, &files);
    if !hits.is_empty() {
        bail!(
            "check-no-unit-tests: unit and crate tests are not kept here. Prove a change with an E2E scenario in \
             crates/hyprlayer-e2e/tests, a TLA+ rule (.claude/skills/verify-*), or a live verify-hyprlayer check:\n  {}",
            hits.join("\n  ")
        );
    }
    println!("check-no-unit-tests: {} files clean", files.len());
    Ok(())
}
