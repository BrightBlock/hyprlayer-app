//! Enforces module layering in `hyprlayer-desktop`:
//! 1. Feature modules under `src/features/` form a strict DAG (no 2-cycles or larger SCCs).
//! 2. Foundation modules outside `src/features/` never import `features::*`, except the
//!    explicit shell-wiring allowlist below.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Non-feature files that legitimately wire features together at the shell boundary.
/// Every other file under `src/` (including `config.rs`, `services.rs`, `state/`, `update.rs`,
/// `navigation/toast.rs`, `tabs/kinds.rs`, `tabs/tree.rs`, `seams.rs`, etc.) is foundation and
/// must stay free of `features::*` imports.
const SHELL_WIRING_ALLOWLIST: &[&str] = &[
    "desktop.rs",
    "drive.rs",
    "perf.rs",
    "shell.rs",
    "navigation/drawer.rs",
    "navigation/goal.rs",
    "navigation/mod.rs",
    "navigation/tests.rs",
    "navigation/titlebar.rs",
    "navigation/workshop.rs",
    "tabs/seed.rs",
    "tabs/view.rs",
];

fn src_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Strips `//` line comments, `/* ... */` block comments, and double-quoted string literals
/// so doc comments and test strings do not produce false positives.
fn strip_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        // Line comment
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (nested)
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        // Raw string literal r#"..."# or br#"..."#
        let raw_start = if bytes[i] == b'b' && bytes.get(i + 1) == Some(&b'r') {
            Some(i + 1)
        } else if bytes[i] == b'r' {
            Some(i)
        } else {
            None
        };
        if let Some(r_idx) = raw_start.filter(|&r_idx| {
            (bytes.get(r_idx + 1) == Some(&b'"') || bytes.get(r_idx + 1) == Some(&b'#'))
                && !out
                    .as_bytes()
                    .last()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        }) {
            let mut j = r_idx + 1;
            while bytes.get(j) == Some(&b'#') {
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                let hashes = j - (r_idx + 1);
                i = j + 1;
                while i < bytes.len() {
                    if bytes[i] == b'"'
                        && bytes.get(i + 1..i + 1 + hashes) == Some(&vec![b'#'; hashes][..])
                    {
                        i += 1 + hashes;
                        break;
                    }
                    i += 1;
                }
                out.push(' ');
                continue;
            }
        }
        // Char / byte-char literal ('"', '\'', '\u{...}', etc.) — must not swallow lifetimes ('a).
        if let Some(end) = char_literal_end(src, i) {
            i = end;
            out.push(' ');
            continue;
        }
        // Standard string literal "..."
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(' ');
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// If `src[start..]` begins a Rust char literal (`'"'`, `'\''`, `'\n'`, `'\x7f'`, `'\u{1F600}'`),
/// returns the byte index just past its closing `'`. Lifetimes like `'a` return `None`.
fn char_literal_end(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(start) != Some(&b'\'') {
        return None;
    }
    let next = *bytes.get(start + 1)?;
    if next == b'\\' {
        let esc = *bytes.get(start + 2)?;
        let close = match esc {
            b'x' => start + 5,
            b'u' if bytes.get(start + 3) == Some(&b'{') => {
                let rel = src[start + 4..].find('}')?;
                start + 4 + rel + 1
            }
            _ => start + 3,
        };
        (bytes.get(close) == Some(&b'\'')).then_some(close + 1)
    } else if next != b'\'' && next != b'\n' && next != b'\r' {
        let ch = src[start + 1..].chars().next()?;
        let close = start + 1 + ch.len_utf8();
        (bytes.get(close) == Some(&b'\'')).then_some(close + 1)
    } else {
        None
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn read_ident(s: &str, start: usize) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    let mut end = start;
    while end < bytes.len() && is_ident_char(bytes[end]) {
        end += 1;
    }
    (end > start).then(|| (&s[start..end], end))
}

/// Extracts all feature names referenced via `crate::features::<name>` or
/// `crate::features::{<name1>, <name2>::...}` in stripped Rust source.
fn referenced_features(code: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let needle = "crate::features::";
    let mut pos = 0;
    while let Some(rel) = code[pos..].find(needle) {
        let mut idx = pos + rel + needle.len();
        pos = idx;
        while code
            .as_bytes()
            .get(idx)
            .is_some_and(u8::is_ascii_whitespace)
        {
            idx += 1;
        }
        if code.as_bytes().get(idx) == Some(&b'{') {
            // Scan matching brace group at depth 1 and pick each top-level identifier.
            idx += 1;
            let mut depth = 1usize;
            let mut expect_head = true;
            while idx < code.len() && depth > 0 {
                let b = code.as_bytes()[idx];
                match b {
                    b'{' => {
                        depth += 1;
                        idx += 1;
                    }
                    b'}' => {
                        depth -= 1;
                        idx += 1;
                    }
                    b',' if depth == 1 => {
                        expect_head = true;
                        idx += 1;
                    }
                    b if b.is_ascii_whitespace() => {
                        idx += 1;
                    }
                    _ if depth == 1 && expect_head => {
                        if let Some((ident, next)) = read_ident(code, idx) {
                            if ident != "self" {
                                out.insert(ident.to_string());
                            }
                            idx = next;
                        } else {
                            idx += 1;
                        }
                        expect_head = false;
                    }
                    _ => {
                        idx += 1;
                    }
                }
            }
        } else if let Some((ident, _)) = read_ident(code, idx) {
            if ident != "self" {
                out.insert(ident.to_string());
            }
        }
    }
    out
}

/// Returns true if stripped source contains a token-bounded `features::` path reference.
fn mentions_features_path(code: &str) -> bool {
    let needle = "features::";
    let mut pos = 0;
    while let Some(rel) = code[pos..].find(needle) {
        let start = pos + rel;
        pos = start + needle.len();
        let prev_is_ident = start > 0 && is_ident_char(code.as_bytes()[start - 1]);
        if !prev_is_ident {
            return true;
        }
    }
    false
}

/// Tarjan's strongly connected components algorithm; returns all SCCs with size > 1.
fn find_cycle_sccs(edges: &BTreeMap<String, BTreeSet<String>>) -> Vec<Vec<String>> {
    struct State<'a> {
        edges: &'a BTreeMap<String, BTreeSet<String>>,
        index: usize,
        indices: BTreeMap<String, usize>,
        lowlink: BTreeMap<String, usize>,
        stack: Vec<String>,
        on_stack: BTreeSet<String>,
        sccs: Vec<Vec<String>>,
    }

    fn strongconnect(v: &str, st: &mut State<'_>) {
        let idx = st.index;
        st.index += 1;
        st.indices.insert(v.to_string(), idx);
        st.lowlink.insert(v.to_string(), idx);
        st.stack.push(v.to_string());
        st.on_stack.insert(v.to_string());

        let neighbors: Vec<String> = st.edges.get(v).into_iter().flatten().cloned().collect();
        for w in neighbors {
            if !st.indices.contains_key(&w) {
                strongconnect(&w, st);
                let low_w = st.lowlink[&w];
                let low_v = st.lowlink.get_mut(v).unwrap();
                *low_v = (*low_v).min(low_w);
            } else if st.on_stack.contains(&w) {
                let idx_w = st.indices[&w];
                let low_v = st.lowlink.get_mut(v).unwrap();
                *low_v = (*low_v).min(idx_w);
            }
        }

        if st.lowlink[v] == st.indices[v] {
            let mut scc = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack.remove(&w);
                let done = w == v;
                scc.push(w);
                if done {
                    break;
                }
            }
            if scc.len() > 1 {
                scc.sort();
                st.sccs.push(scc);
            }
        }
    }

    let nodes: BTreeSet<String> = edges
        .keys()
        .cloned()
        .chain(edges.values().flatten().cloned())
        .collect();
    let mut state = State {
        edges,
        index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        sccs: Vec::new(),
    };
    for node in &nodes {
        if !state.indices.contains_key(node) {
            strongconnect(node, &mut state);
        }
    }
    state.sccs.sort();
    state.sccs
}

#[test]
fn features_have_no_import_cycles() {
    let features_dir = src_root().join("features");
    let mut files = Vec::new();
    collect_rs_files(&features_dir, &mut files);

    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for file in files {
        let rel = file.strip_prefix(&features_dir).unwrap();
        let Some(src_feature) = rel.iter().next().and_then(|s| s.to_str()) else {
            continue;
        };
        // Skip `features/mod.rs` itself (the top-level module index).
        if rel.components().count() == 1 {
            continue;
        }
        let raw = fs::read_to_string(&file).expect("read feature source");
        let code = strip_comments_and_strings(&raw);
        for target in referenced_features(&code) {
            if target != src_feature {
                edges
                    .entry(src_feature.to_string())
                    .or_default()
                    .insert(target);
            }
        }
    }

    let sccs = find_cycle_sccs(&edges);
    assert!(
        sccs.is_empty(),
        "cross-feature import cycle(s) detected in hyprlayer-desktop/src/features/:\n{}",
        sccs.iter()
            .map(|scc| {
                let members: BTreeSet<&str> = scc.iter().map(String::as_str).collect();
                let internal: Vec<String> = scc
                    .iter()
                    .flat_map(|src| {
                        edges
                            .get(src)
                            .into_iter()
                            .flatten()
                            .filter(|dst| members.contains(dst.as_str()))
                            .map(move |dst| format!("    {src} -> {dst}"))
                    })
                    .collect();
                format!("  SCC [{}]:\n{}", scc.join(", "), internal.join("\n"))
            })
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn foundation_modules_do_not_import_features() {
    let root = src_root();
    let features_dir = root.join("features");
    let allowlist: BTreeSet<&str> = SHELL_WIRING_ALLOWLIST.iter().copied().collect();

    let mut files = Vec::new();
    collect_rs_files(&root, &mut files);

    let mut violations = Vec::new();
    for file in files {
        if file.starts_with(&features_dir) {
            continue;
        }
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if allowlist.contains(rel.as_str()) {
            continue;
        }
        let raw = fs::read_to_string(&file).expect("read foundation source");
        let code = strip_comments_and_strings(&raw);
        if mentions_features_path(&code) {
            violations.push(rel);
        }
    }

    assert!(
        violations.is_empty(),
        "foundation module(s) outside the shell-wiring allowlist reference `features::*`:\n  {}",
        violations.join("\n  ")
    );
}

#[test]
fn detector_catches_cycles_and_ignores_comments() {
    let sample = r#"
        // crate::features::commented_out::Foo;
        /* crate::features::block_comment::Bar; */
        let s = "crate::features::in_string::Baz";
        use crate::features::{alpha::One, beta, self};
        use crate::features::gamma::Thing;
    "#;
    let stripped = strip_comments_and_strings(sample);
    let refs = referenced_features(&stripped);
    let expected: BTreeSet<String> = ["alpha", "beta", "gamma"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(refs, expected);

    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    edges.entry("a".into()).or_default().insert("b".into());
    edges.entry("b".into()).or_default().insert("c".into());
    edges.entry("c".into()).or_default().insert("a".into());
    edges.entry("d".into()).or_default().insert("a".into());
    assert_eq!(
        find_cycle_sccs(&edges),
        vec![vec!["a".to_string(), "b".to_string(), "c".to_string()]]
    );
}

#[test]
fn detector_handles_char_literals_and_lifetimes() {
    let sample = r#"
        fn quote<'a>(x: &'a str) -> (char, u8, char) {
            let open = '"';
            let _ = crate::features::between_quotes::Item;
            let close = '"';
            let escaped = '\'';
            let byte = b'"';
            let _ = crate::features::after_byte_quote::Thing;
            let _ = (x, open, close, escaped, byte);
            ('\u{22}', b'\'', '\\')
        }
    "#;
    let stripped = strip_comments_and_strings(sample);
    let refs = referenced_features(&stripped);
    let expected: BTreeSet<String> = ["between_quotes", "after_byte_quote"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(refs, expected);
}
