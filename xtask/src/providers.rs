use crate::diff::{
    ChangedFile, FileStore, ImportPath, ImportSet, RevertDiff, changed_rust_files, collect_specs,
    flatten_use_tree, is_generated, normalize_path, resolve_base, revert_diffs,
};
use crate::unit_tests::strip_comments;
use anyhow::{Result, anyhow, bail};
use proc_macro2::{LineColumn, TokenStream, TokenTree};
use std::collections::BTreeMap;
use std::path::Path;
use syn::visit::{self, Visit};
use syn::{ItemMod, ItemUse};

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
    "crates/hyprlayer-core/src/runtime/sessions/launch/mod.rs",
    "crates/hyprlayer-core/src/runtime/sessions/launch/one_shot.rs",
    "crates/hyprlayer-proto/src/lib.rs",
];

const LAUNCHER_PREFIX: &str = "crates/hyprlayer-core/src/runtime/sessions/launch/";

const PROVIDER_WORDS: &[&str] = &["claude", "codex", "opencode", "antigravity"];

#[derive(Debug, Clone)]
struct Hit {
    line: usize,
    token: String,
    text: String,
}

#[derive(Debug, Clone)]
struct ImportHit {
    path: ImportPath,
    line: usize,
    text: String,
}

#[derive(Debug, Default)]
struct FileScan {
    imports: Vec<ImportHit>,
    code_hits: Vec<Hit>,
}

struct FileDelta {
    path: String,
    code_before: usize,
    code_after: usize,
    new_imports: Vec<ImportHit>,
    added_code: Vec<Hit>,
}

fn is_shared_file(path: &str) -> bool {
    let norm = normalize_path(path);
    norm.starts_with("crates/")
        && !ALLOWED_EXACT.contains(&norm.as_str())
        && !ALLOWED_PREFIXES.iter().any(|p| norm.starts_with(p))
}

fn crate_and_mod_path(path: &str) -> (String, Vec<String>) {
    let norm = normalize_path(path);
    let Some((crate_dir, inside)) = norm
        .strip_prefix("crates/")
        .and_then(|rest| rest.split_once("/src/"))
    else {
        return ("crate".into(), Vec::new());
    };
    let crate_ident = crate_dir.replace('-', "_");
    let mut parts: Vec<String> = inside.split('/').map(str::to_string).collect();
    let trimmed = parts
        .last()
        .and_then(|f| f.strip_suffix(".rs"))
        .map(str::to_string);
    match trimmed.as_deref() {
        Some("mod" | "lib" | "main") => {
            parts.pop();
        }
        Some(stem) => {
            if let Some(last) = parts.last_mut() {
                *last = stem.to_string();
            }
        }
        None => {}
    }
    (crate_ident, parts)
}

fn resolve_super_segments(
    crate_ident: &str,
    mod_path: &[String],
    segments: &[String],
) -> Vec<String> {
    let supers = segments
        .iter()
        .take_while(|s| s.as_str() == "super")
        .count();
    if supers > mod_path.len() {
        return segments.to_vec();
    }
    std::iter::once(crate_ident.to_string())
        .chain(mod_path[..mod_path.len() - supers].iter().cloned())
        .chain(segments[supers..].iter().cloned())
        .collect()
}

fn normalize_use_segments(
    crate_ident: &str,
    mod_path: &[String],
    leading_colon: bool,
    segments: &[String],
) -> Vec<String> {
    if leading_colon {
        return segments.to_vec();
    }
    match segments.first().map(String::as_str) {
        Some("crate") => std::iter::once(crate_ident.to_string())
            .chain(segments[1..].iter().cloned())
            .collect(),
        Some("self") => std::iter::once(crate_ident.to_string())
            .chain(mod_path.iter().cloned())
            .chain(segments[1..].iter().cloned())
            .collect(),
        Some("super") => resolve_super_segments(crate_ident, mod_path, segments),
        _ => segments.to_vec(),
    }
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

fn launcher_provider(path: &str) -> Option<&'static str> {
    let norm = normalize_path(path);
    let stem = norm.strip_prefix(LAUNCHER_PREFIX)?.strip_suffix(".rs")?;
    PROVIDER_WORDS.iter().copied().find(|&p| p == stem)
}

fn literal_owner(val: &str) -> Option<&'static str> {
    if val.eq_ignore_ascii_case("claude") || val.eq_ignore_ascii_case("claude-code") {
        Some("claude")
    } else if val.eq_ignore_ascii_case("codex") {
        Some("codex")
    } else if val.eq_ignore_ascii_case("opencode") {
        Some("opencode")
    } else if val.eq_ignore_ascii_case("antigravity") || val.eq_ignore_ascii_case("agy") {
        Some("antigravity")
    } else {
        None
    }
}

fn ident_names_provider(raw: &str, own_provider: Option<&str>) -> bool {
    let ident = raw.strip_prefix("r#").unwrap_or(raw);
    let lower = ident.to_ascii_lowercase();
    let names_word = PROVIDER_WORDS
        .iter()
        .any(|&w| Some(w) != own_provider && lower.contains(w));
    let names_agy = own_provider != Some("antigravity") && has_agy_segment(ident);
    names_word || names_agy
}

fn literal_names_provider(raw: &str, own_provider: Option<&str>) -> Option<String> {
    let lit = syn::parse_str::<syn::LitStr>(raw).ok()?;
    let val = lit.value();
    let owner = literal_owner(&val)?;
    (Some(owner) != own_provider).then(|| raw.to_string())
}

fn line_text(lines: &[&str], line: usize) -> String {
    lines
        .get(line.saturating_sub(1))
        .copied()
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn make_hit(line: usize, token: String, lines: &[&str]) -> Hit {
    Hit {
        line,
        token,
        text: line_text(lines, line),
    }
}

struct UseCollector<'a> {
    crate_ident: String,
    mod_path: Vec<String>,
    own_provider: Option<&'static str>,
    lines: &'a [&'a str],
    use_spans: Vec<(LineColumn, LineColumn)>,
    imports: Vec<ImportHit>,
    rename_hits: Vec<Hit>,
}

impl<'ast> Visit<'ast> for UseCollector<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if node.content.is_some() {
            self.mod_path.push(node.ident.to_string());
            visit::visit_item_mod(self, node);
            self.mod_path.pop();
        }
    }

    fn visit_item_use(&mut self, node: &'ast ItemUse) {
        self.use_spans
            .push((node.use_token.span.start(), node.semi_token.span.end()));
        for raw in flatten_use_tree(&node.tree) {
            let norm = normalize_use_segments(
                &self.crate_ident,
                &self.mod_path,
                node.leading_colon.is_some(),
                &raw.segments,
            );
            if norm
                .iter()
                .any(|seg| ident_names_provider(seg, self.own_provider))
            {
                self.imports.push(ImportHit {
                    path: ImportPath {
                        segments: norm,
                        glob: raw.glob,
                    },
                    line: raw.line,
                    text: line_text(self.lines, raw.line),
                });
            } else if let Some((alias, alias_line)) = raw.rename
                && ident_names_provider(&alias, self.own_provider)
            {
                self.rename_hits
                    .push(make_hit(alias_line, alias, self.lines));
            }
        }
    }
}

fn inside_use(pos: LineColumn, spans: &[(LineColumn, LineColumn)]) -> bool {
    spans.iter().any(|&(start, end)| pos >= start && pos <= end)
}

fn collect_tokens(
    stream: TokenStream,
    lines: &[&str],
    use_spans: &[(LineColumn, LineColumn)],
    own_provider: Option<&str>,
) -> Vec<Hit> {
    stream
        .into_iter()
        .flat_map(|tree| match tree {
            TokenTree::Group(g) => collect_tokens(g.stream(), lines, use_spans, own_provider),
            TokenTree::Ident(id) => {
                let pos = id.span().start();
                let raw = id.to_string();
                (!inside_use(pos, use_spans) && ident_names_provider(&raw, own_provider))
                    .then(|| make_hit(pos.line, raw, lines))
                    .into_iter()
                    .collect()
            }
            TokenTree::Literal(lit) => {
                let pos = lit.span().start();
                (!inside_use(pos, use_spans))
                    .then(|| literal_names_provider(&lit.to_string(), own_provider))
                    .flatten()
                    .map(|tok| make_hit(pos.line, tok, lines))
                    .into_iter()
                    .collect()
            }
            TokenTree::Punct(_) => Vec::new(),
        })
        .collect()
}

fn scan_source(path: &str, src: &str) -> Result<FileScan> {
    if is_generated(src) {
        return Ok(FileScan::default());
    }
    let _ = src
        .parse::<TokenStream>()
        .map_err(|err| anyhow!("check-providers: {path}: failed to lex Rust ({err})"))?;
    // WHY: proc_macro2 turns `///` doc comments into `#[doc = "..."]` tokens, so blank comments before lexing.
    let stripped = strip_comments(src);
    let stream = stripped
        .parse::<TokenStream>()
        .map_err(|err| anyhow!("check-providers: {path}: failed to lex Rust ({err})"))?;
    let parsed = syn::parse2::<syn::File>(stream.clone())
        .map_err(|err| anyhow!("check-providers: {path}: failed to parse Rust ({err})"))?;
    let lines: Vec<&str> = src.lines().collect();
    let (crate_ident, mod_path) = crate_and_mod_path(path);
    let own_provider = launcher_provider(path);
    let mut collector = UseCollector {
        crate_ident,
        mod_path,
        own_provider,
        lines: &lines,
        use_spans: Vec::new(),
        imports: Vec::new(),
        rename_hits: Vec::new(),
    };
    collector.visit_file(&parsed);
    let mut code_hits = collect_tokens(stream, &lines, &collector.use_spans, own_provider);
    code_hits.extend(collector.rename_hits);
    Ok(FileScan {
        imports: collector.imports,
        code_hits,
    })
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

fn scan_at_rev(store: &FileStore, rev: &str, path: Option<&str>) -> FileScan {
    path.filter(|p| is_shared_file(p))
        .and_then(|p| store.at_rev(rev, p).map(|src| (p, src)))
        .and_then(|(p, src)| scan_source(p, src).ok())
        .unwrap_or_default()
}

struct RevertAllowance {
    imports: ImportSet,
    code_pool: BTreeMap<(String, String), usize>,
}

fn accumulate_revert(revert: &RevertDiff, store: &FileStore, out: &mut RevertAllowance) {
    let mut parent_hits = Vec::new();
    let mut sha_hits = Vec::new();
    for file in &revert.files {
        let before = scan_at_rev(store, &revert.parent, file.old_path.as_deref());
        let after = scan_at_rev(store, &revert.sha, file.new_path.as_deref());
        before
            .imports
            .iter()
            .for_each(|i| out.imports.insert(&i.path));
        parent_hits.extend(before.code_hits);
        sha_hits.extend(after.code_hits);
    }
    for hit in added_hits(&sha_hits, &parent_hits) {
        *out.code_pool.entry((hit.token, hit.text)).or_default() += 1;
    }
}

fn collect_revert_allowance(reverts: &[RevertDiff], store: &FileStore) -> RevertAllowance {
    let mut out = RevertAllowance {
        imports: ImportSet::default(),
        code_pool: BTreeMap::new(),
    };
    for revert in reverts {
        accumulate_revert(revert, store, &mut out);
    }
    out
}

fn filter_reverted_hits(
    added: Vec<Hit>,
    pool: &mut BTreeMap<(String, String), usize>,
) -> (Vec<Hit>, usize) {
    let mut kept = Vec::new();
    let mut restored = 0usize;
    for hit in added {
        let key = (hit.token.clone(), hit.text.clone());
        match pool.get_mut(&key) {
            Some(count) if *count > 0 => {
                *count -= 1;
                restored += 1;
            }
            _ => kept.push(hit),
        }
    }
    (kept, restored)
}

fn format_import_path(path: &ImportPath) -> String {
    let joined = path.segments.join("::");
    if path.glob {
        format!("{joined}::*")
    } else {
        joined
    }
}

fn format_file_delta(d: &FileDelta, show_code: bool) -> Vec<String> {
    let mut lines: BTreeMap<usize, (Vec<String>, String)> = BTreeMap::new();
    for imp in &d.new_imports {
        let entry = lines
            .entry(imp.line)
            .or_insert_with(|| (Vec::new(), imp.text.clone()));
        entry
            .0
            .push(format!("use {}", format_import_path(&imp.path)));
    }
    if show_code && d.code_after > d.code_before {
        for hit in &d.added_code {
            let entry = lines
                .entry(hit.line)
                .or_insert_with(|| (Vec::new(), hit.text.clone()));
            entry.0.push(hit.token.clone());
        }
    }
    if lines.is_empty() {
        return Vec::new();
    }
    let header = format!(
        "  {} (new imports: {}, code uses: {} -> {})",
        d.path,
        d.new_imports.len(),
        d.code_before,
        d.code_after
    );
    let shown = lines.iter().take(10).map(|(line, (tokens, text))| {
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

fn format_failure(new_imports: usize, net_code: usize, deltas: &[FileDelta]) -> String {
    let header = format!(
        "check-providers: +{new_imports} provider import(s) and +{net_code} code reference(s) added across \
         shared files. Put provider behavior in crates/hyprlayer-core/src/{{claude,codex,opencode,antigravity}}/ \
         behind AgentDriver (crates/hyprlayer-core/src/agent.rs), provider facts on Harness in \
         crates/hyprlayer-models/src/agent.rs, stage policy in crates/hyprlayer-core/src/capability.rs, \
         and wire feature flags in crates/hyprlayer-proto/src/lib.rs:"
    );
    let show_code = net_code > 0;
    std::iter::once(header)
        .chain(deltas.iter().flat_map(|d| format_file_delta(d, show_code)))
        .collect::<Vec<_>>()
        .join("\n")
}

struct RawFilePair {
    path: String,
    before: FileScan,
    after: FileScan,
}

fn scan_changed_files(
    root: &Path,
    base: &str,
    head: Option<&str>,
    files: &[ChangedFile],
    store: &FileStore,
) -> Result<Vec<RawFilePair>> {
    files
        .iter()
        .filter_map(|file| {
            let old_shared = file.old_path.as_deref().filter(|p| is_shared_file(p));
            let new_shared = file.new_path.as_deref().filter(|p| is_shared_file(p));
            let path = new_shared.or(old_shared)?.to_string();
            Some((path, old_shared, new_shared))
        })
        .map(|(path, old_shared, new_shared)| {
            let before = scan_at_rev(store, base, old_shared);
            let after = match new_shared {
                Some(p) => match store.after(root, head, p)? {
                    Some(src) => scan_source(p, &src)?,
                    None => FileScan::default(),
                },
                None => FileScan::default(),
            };
            Ok(RawFilePair {
                path,
                before,
                after,
            })
        })
        .collect()
}

fn check_launchers(root: &Path, head: Option<&str>) -> Result<()> {
    let paths: Vec<String> = PROVIDER_WORDS
        .iter()
        .map(|own| format!("{LAUNCHER_PREFIX}{own}.rs"))
        .collect();
    let specs: Vec<(String, String)> = head
        .into_iter()
        .flat_map(|rev| paths.iter().map(move |p| (rev.to_string(), p.clone())))
        .collect();
    let store = FileStore::load(root, &specs)?;
    let mut violations = Vec::new();
    for path in paths {
        let Some(src) = store.after(root, head, &path)? else {
            continue;
        };
        let scan = scan_source(&path, &src)?;
        if scan.imports.is_empty() && scan.code_hits.is_empty() {
            continue;
        }
        let delta = FileDelta {
            path,
            code_before: 0,
            code_after: scan.code_hits.len(),
            new_imports: scan.imports,
            added_code: scan.code_hits,
        };
        violations.extend(format_file_delta(&delta, true));
    }
    if !violations.is_empty() {
        bail!(
            "check-providers: per-provider launcher(s) under {LAUNCHER_PREFIX} reference another provider \
             (only mod.rs and one_shot.rs may name all four):\n{}",
            violations.join("\n")
        );
    }
    Ok(())
}

pub fn check(root: &Path, base_rev: Option<&str>, head_rev: Option<&str>) -> Result<()> {
    check_launchers(root, head_rev)?;
    let Some(base) = resolve_base(root, base_rev, head_rev)? else {
        println!("check-providers: no origin/main or main to diff against, skipped");
        return Ok(());
    };
    let files = changed_rust_files(root, &base, head_rev)?;
    let reverts = revert_diffs(root, &base, head_rev)?;
    let specs = collect_specs(&base, head_rev, &files, &reverts, is_shared_file);
    let store = FileStore::load(root, &specs)?;
    let pairs = scan_changed_files(root, &base, head_rev, &files, &store)?;
    let mut allowance = collect_revert_allowance(&reverts, &store);
    for pair in &pairs {
        for imp in &pair.before.imports {
            allowance.imports.insert(&imp.path);
        }
    }
    let mut restored_code = 0usize;
    let deltas: Vec<FileDelta> = pairs
        .into_iter()
        .map(|pair| {
            let new_imports = pair
                .after
                .imports
                .into_iter()
                .filter(|imp| !allowance.imports.is_covered(&imp.path))
                .collect();
            let raw_added = added_hits(&pair.before.code_hits, &pair.after.code_hits);
            let (added_code, restored) = filter_reverted_hits(raw_added, &mut allowance.code_pool);
            restored_code += restored;
            FileDelta {
                path: pair.path,
                code_before: pair.before.code_hits.len(),
                code_after: pair.after.code_hits.len(),
                new_imports,
                added_code,
            }
        })
        .collect();
    let total_before: usize = deltas.iter().map(|d| d.code_before).sum();
    let total_after: usize = deltas.iter().map(|d| d.code_after).sum();
    let new_imports: usize = deltas.iter().map(|d| d.new_imports.len()).sum();
    let net_code = total_after
        .saturating_sub(restored_code)
        .saturating_sub(total_before);
    if new_imports > 0 || net_code > 0 {
        bail!("{}", format_failure(new_imports, net_code, &deltas));
    }
    let effective_delta =
        total_after.saturating_sub(restored_code) as isize - total_before as isize;
    println!(
        "check-providers: {} shared Rust file(s) since {} add no provider references (net {:+})",
        deltas.len(),
        crate::git::short(root, &base),
        effective_delta
    );
    Ok(())
}
