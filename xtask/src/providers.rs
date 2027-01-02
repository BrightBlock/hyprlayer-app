use crate::diff::{
    ChangedFile, is_generated, normalize_path, read_after, read_at_rev, resolve_base,
};
use crate::unit_tests::strip_comments;
use anyhow::{Result, anyhow, bail};
use proc_macro2::{TokenStream, TokenTree};
use std::collections::BTreeMap;
use std::path::Path;

const ALLOWED_PREFIXES: &[&str] = &[
    "crates/hyprlayer-core/src/claude/",
    "crates/hyprlayer-core/src/codex/",
    "crates/hyprlayer-core/src/opencode/",
    "crates/hyprlayer-core/src/antigravity/",
    "crates/hyprlayer-e2e/",
    "crates/hyprlayer-verify/",
];

const ALLOWED_EXACT: &[&str] = &[
    "crates/hyprlayer-models/src/agent.rs",
    "crates/hyprlayer-core/src/capability.rs",
    "crates/hyprlayer-core/src/agent.rs",
    "crates/hyprlayer-proto/src/lib.rs",
];

const PROVIDER_WORDS: &[&str] = &["claude", "codex", "opencode", "antigravity"];
const EXACT_LITERALS: &[&str] = &[
    "claude",
    "claude-code",
    "codex",
    "opencode",
    "antigravity",
    "agy",
];

#[derive(Debug, Clone)]
struct Hit {
    line: usize,
    token: String,
    text: String,
}

struct FileDelta {
    path: String,
    before: usize,
    after: usize,
    added: Vec<Hit>,
}

fn is_shared_file(path: &str) -> bool {
    let norm = normalize_path(path);
    norm.starts_with("crates/")
        && !ALLOWED_EXACT.contains(&norm.as_str())
        && !ALLOWED_PREFIXES.iter().any(|p| norm.starts_with(p))
}

fn has_agy_segment(ident: &str) -> bool {
    let bytes = ident.as_bytes();
    (0..bytes.len()).any(|i| {
        let prev = i.checked_sub(1).and_then(|p| bytes.get(p)).copied();
        let next = bytes.get(i + 3).copied();
        match bytes.get(i..i + 3) {
            Some(b"agy") | Some(b"AGY") => {
                prev.is_none_or(|b| b == b'_') && next.is_none_or(|b| b == b'_')
            }
            Some(b"Agy") => {
                prev.is_none_or(|b| !b.is_ascii_uppercase())
                    && next.is_none_or(|b| !b.is_ascii_lowercase())
            }
            _ => false,
        }
    })
}

fn ident_names_provider(raw: &str) -> bool {
    let ident = raw.strip_prefix("r#").unwrap_or(raw);
    let lower = ident.to_ascii_lowercase();
    PROVIDER_WORDS.iter().any(|w| lower.contains(w)) || has_agy_segment(ident)
}

fn literal_names_provider(raw: &str) -> Option<String> {
    let lit = syn::parse_str::<syn::LitStr>(raw).ok()?;
    let val = lit.value();
    EXACT_LITERALS
        .iter()
        .any(|w| val.eq_ignore_ascii_case(w))
        .then_some(raw.to_string())
}

fn make_hit(line: usize, token: String, lines: &[&str]) -> Hit {
    let text = lines
        .get(line.saturating_sub(1))
        .copied()
        .unwrap_or_default()
        .trim()
        .to_string();
    Hit { line, token, text }
}

fn collect_tokens(stream: TokenStream, lines: &[&str]) -> Vec<Hit> {
    stream
        .into_iter()
        .flat_map(|tree| match tree {
            TokenTree::Group(g) => collect_tokens(g.stream(), lines),
            TokenTree::Ident(id) => {
                let raw = id.to_string();
                ident_names_provider(&raw)
                    .then(|| make_hit(id.span().start().line, raw, lines))
                    .into_iter()
                    .collect()
            }
            TokenTree::Literal(lit) => literal_names_provider(&lit.to_string())
                .map(|tok| make_hit(lit.span().start().line, tok, lines))
                .into_iter()
                .collect(),
            TokenTree::Punct(_) => Vec::new(),
        })
        .collect()
}

fn provider_hits(src: &str) -> Result<Vec<Hit>, proc_macro2::LexError> {
    if is_generated(src) {
        return Ok(Vec::new());
    }
    let _ = src.parse::<TokenStream>()?;
    // WHY: proc_macro2 turns `///` doc comments into `#[doc = "..."]` tokens, so blank comments before lexing.
    let stream = strip_comments(src).parse::<TokenStream>()?;
    let lines: Vec<&str> = src.lines().collect();
    Ok(collect_tokens(stream, &lines))
}

fn added_hits(before: &[Hit], after: &[Hit]) -> Vec<Hit> {
    let mut remaining =
        before
            .iter()
            .fold(BTreeMap::<(&str, &str), usize>::new(), |mut acc, hit| {
                *acc.entry((hit.token.as_str(), hit.text.as_str()))
                    .or_default() += 1;
                acc
            });
    after
        .iter()
        .filter(|hit| {
            let key = (hit.token.as_str(), hit.text.as_str());
            match remaining.get_mut(&key) {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    false
                }
                _ => true,
            }
        })
        .cloned()
        .collect()
}

fn evaluate_file(
    root: &Path,
    base: &str,
    head: Option<&str>,
    file: &ChangedFile,
) -> Result<Option<FileDelta>> {
    let old_shared = file.old_path.as_deref().filter(|p| is_shared_file(p));
    let new_shared = file.new_path.as_deref().filter(|p| is_shared_file(p));
    let Some(path) = new_shared.or(old_shared).map(str::to_string) else {
        return Ok(None);
    };
    let before = old_shared
        .and_then(|p| read_at_rev(root, base, p))
        .and_then(|src| provider_hits(&src).ok())
        .unwrap_or_default();
    let after = match new_shared.and_then(|p| read_after(root, head, p).map(|src| (p, src))) {
        Some((p, src)) => provider_hits(&src)
            .map_err(|err| anyhow!("check-providers: {p}: failed to lex Rust ({err})"))?,
        None => Vec::new(),
    };
    let added = if after.len() > before.len() {
        added_hits(&before, &after)
    } else {
        Vec::new()
    };
    Ok(Some(FileDelta {
        path,
        before: before.len(),
        after: after.len(),
        added,
    }))
}

fn group_hits_by_line(hits: &[Hit]) -> Vec<(usize, Vec<&str>, &str)> {
    hits.iter()
        .fold(
            BTreeMap::<usize, (Vec<&str>, &str)>::new(),
            |mut acc, hit| {
                let entry = acc
                    .entry(hit.line)
                    .or_insert_with(|| (Vec::new(), hit.text.as_str()));
                entry.0.push(hit.token.as_str());
                acc
            },
        )
        .into_iter()
        .map(|(line, (tokens, text))| (line, tokens, text))
        .collect()
}

fn format_file_delta(d: &FileDelta) -> Vec<String> {
    let header = format!(
        "  {} (+{}: {} -> {})",
        d.path,
        d.after - d.before,
        d.before,
        d.after
    );
    let lines = group_hits_by_line(&d.added);
    let shown = lines.iter().take(10).map(|(line, tokens, text)| {
        format!("    {}:{line} [{}]: {text}", d.path, tokens.join(", "))
    });
    let overflow = lines
        .len()
        .checked_sub(10)
        .filter(|&n| n > 0)
        .map(|n| format!("    ... and {n} more line(s)"));
    std::iter::once(header)
        .chain(shown)
        .chain(overflow)
        .collect()
}

fn format_failure(net: usize, deltas: &[FileDelta]) -> String {
    let header = format!(
        "check-providers: +{net} provider reference(s) added across shared files. Put provider behavior in \
         crates/hyprlayer-core/src/{{claude,codex,opencode,antigravity}}/ behind AgentDriver \
         (crates/hyprlayer-core/src/agent.rs), provider facts on Harness in \
         crates/hyprlayer-models/src/agent.rs, stage policy in crates/hyprlayer-core/src/capability.rs, \
         and wire feature flags in crates/hyprlayer-proto/src/lib.rs:"
    );
    std::iter::once(header)
        .chain(
            deltas
                .iter()
                .filter(|d| d.after > d.before)
                .flat_map(format_file_delta),
        )
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn check(root: &Path, base_rev: Option<&str>, head_rev: Option<&str>) -> Result<()> {
    let Some(base) = resolve_base(root, base_rev, head_rev) else {
        println!("check-providers: no origin/main or main to diff against, skipped");
        return Ok(());
    };
    let files = crate::diff::changed_rust_files(root, &base, head_rev)?;
    let deltas: Vec<FileDelta> = files
        .iter()
        .map(|f| evaluate_file(root, &base, head_rev, f))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    let total_before: usize = deltas.iter().map(|d| d.before).sum();
    let total_after: usize = deltas.iter().map(|d| d.after).sum();
    if total_after > total_before {
        bail!("{}", format_failure(total_after - total_before, &deltas));
    }
    println!(
        "check-providers: {} shared Rust file(s) since {} add no provider references (net {:+})",
        deltas.len(),
        crate::git::short(root, &base),
        total_after as isize - total_before as isize
    );
    Ok(())
}
