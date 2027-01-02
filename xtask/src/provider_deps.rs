use crate::diff::{
    ChangedFile, FileStore, ImportPath, ImportSet, RevertDiff, changed_rust_files, collect_specs,
    flatten_use_tree, is_generated, normalize_path, resolve_base, revert_diffs,
};
use anyhow::{Result, bail};
use proc_macro2::{TokenStream, TokenTree};
use std::collections::BTreeMap;
use std::path::Path;
use syn::visit::{self, Visit};
use syn::{Item, ItemMod, ItemUse, Macro, Path as SynPath, Visibility};

const CORE_PREFIX: &str = "crates/hyprlayer-core/src/";
const CORE_LIB_RS: &str = "crates/hyprlayer-core/src/lib.rs";
const PROVIDERS: &[&str] = &["claude", "codex", "opencode", "antigravity"];
const CHECKED_FOLDERS: &[&str] = &["claude", "codex", "opencode", "antigravity", "contract"];
const FORBIDDEN_MODULES: &[&str] = &[
    "agent",
    "runtime",
    "store",
    "settings",
    "index",
    "skills",
    "chat_agent",
];

type ReexportMap = BTreeMap<String, Vec<String>>;

#[derive(Debug, Clone)]
struct DepHit {
    line: usize,
    target: String,
    text: String,
}

#[derive(Debug, Clone)]
struct ImportDep {
    path: ImportPath,
    target: String,
    line: usize,
    text: String,
}

#[derive(Debug, Default)]
struct FileDeps {
    imports: Vec<ImportDep>,
    code_hits: Vec<DepHit>,
}

struct FileDelta {
    path: String,
    code_before: usize,
    code_after: usize,
    new_imports: Vec<ImportDep>,
    added_code: Vec<DepHit>,
}

struct FolderCheck<'a> {
    provider: &'a str,
    depth: usize,
    lines: &'a [&'a str],
    reexports: &'a ReexportMap,
    imports: Vec<ImportDep>,
    code_hits: Vec<DepHit>,
}

fn provider_of(path: &str) -> Option<(&'static str, usize)> {
    let norm = normalize_path(path);
    let rel = norm.strip_prefix(CORE_PREFIX)?;
    let parts: Vec<&str> = rel.split('/').collect();
    let provider = CHECKED_FOLDERS
        .iter()
        .copied()
        .find(|&p| parts.first() == Some(&p))?;
    let depth = match parts.last() {
        Some(&"mod.rs") => parts.len().saturating_sub(1),
        _ => parts.len(),
    };
    Some((provider, depth))
}

fn collect_item_reexports(item_use: &ItemUse, map: &mut ReexportMap) {
    if matches!(item_use.vis, Visibility::Inherited) || item_use.leading_colon.is_some() {
        return;
    }
    for raw in flatten_use_tree(&item_use.tree)
        .into_iter()
        .filter(|r| !r.glob)
    {
        let segs: Vec<String> = match raw.segments.first().map(String::as_str) {
            Some("crate" | "self") => raw.segments[1..].to_vec(),
            _ => raw.segments,
        };
        let exported = raw
            .rename
            .map(|(alias, _)| alias)
            .or_else(|| segs.last().cloned());
        if let Some(name) = exported.filter(|n| n != "_" && !segs.is_empty()) {
            map.insert(name, segs);
        }
    }
}

fn parse_reexports(src: &str) -> Result<ReexportMap, syn::Error> {
    let file = syn::parse_file(src)?;
    let mut map = ReexportMap::new();
    for item in &file.items {
        if let Item::Use(item_use) = item {
            collect_item_reexports(item_use, &mut map);
        }
    }
    Ok(map)
}

fn is_forbidden(provider: &str, module: &str) -> bool {
    FORBIDDEN_MODULES.contains(&module) || (PROVIDERS.contains(&module) && module != provider)
}

fn crate_root_segments(depth: usize, segments: &[String]) -> Option<&[String]> {
    match segments.first().map(String::as_str) {
        Some("crate") => Some(&segments[1..]),
        Some("super") => {
            let supers = segments
                .iter()
                .take_while(|s| s.as_str() == "super")
                .count();
            (supers == depth).then(|| &segments[supers..])
        }
        _ => None,
    }
}

fn resolve_forbidden(
    provider: &str,
    depth: usize,
    segments: &[String],
    reexports: &ReexportMap,
) -> Option<(String, Vec<String>)> {
    let root_segs = crate_root_segments(depth, segments)?;
    let first = root_segs.first()?;
    let expanded: Vec<String> = match reexports.get(first) {
        Some(target) => target
            .iter()
            .chain(root_segs[1..].iter())
            .cloned()
            .collect(),
        None => root_segs.to_vec(),
    };
    let module = expanded.first()?.clone();
    is_forbidden(provider, &module).then_some((module, expanded))
}

impl<'a> FolderCheck<'a> {
    fn line_text(&self, line: usize) -> String {
        self.lines
            .get(line.saturating_sub(1))
            .copied()
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    fn push_code_hit(&mut self, line: usize, target: String) {
        let text = self.line_text(line);
        self.code_hits.push(DepHit { line, target, text });
    }

    fn scan_macro_tokens(&mut self, stream: TokenStream) {
        let trees: Vec<TokenTree> = stream.into_iter().collect();
        let mut i = 0;
        while i < trees.len() {
            match &trees[i] {
                TokenTree::Group(g) => {
                    self.scan_macro_tokens(g.stream());
                    i += 1;
                }
                TokenTree::Ident(_) => {
                    let (segs, line, next) = read_token_path(&trees, i);
                    if let Some((target, _)) =
                        resolve_forbidden(self.provider, self.depth, &segs, self.reexports)
                    {
                        self.push_code_hit(line, target);
                    }
                    i = next;
                }
                _ => i += 1,
            }
        }
    }
}

fn is_double_colon(trees: &[TokenTree], at: usize) -> bool {
    matches!(
        (trees.get(at), trees.get(at + 1)),
        (Some(TokenTree::Punct(a)), Some(TokenTree::Punct(b)))
            if a.as_char() == ':' && b.as_char() == ':'
    )
}

fn read_token_path(trees: &[TokenTree], start: usize) -> (Vec<String>, usize, usize) {
    let mut segs = Vec::new();
    let mut line = 1;
    let mut i = start;
    while let Some(TokenTree::Ident(id)) = trees.get(i) {
        if segs.is_empty() {
            line = id.span().start().line;
        }
        segs.push(id.to_string());
        i += 1;
        if is_double_colon(trees, i) && matches!(trees.get(i + 2), Some(TokenTree::Ident(_))) {
            i += 2;
        } else {
            break;
        }
    }
    (segs, line, i.max(start + 1))
}

impl<'ast> Visit<'ast> for FolderCheck<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if node.content.is_some() {
            self.depth += 1;
            visit::visit_item_mod(self, node);
            self.depth -= 1;
        }
    }

    fn visit_item_use(&mut self, node: &'ast ItemUse) {
        if node.leading_colon.is_some() {
            return;
        }
        for raw in flatten_use_tree(&node.tree) {
            if let Some((target, expanded)) =
                resolve_forbidden(self.provider, self.depth, &raw.segments, self.reexports)
            {
                let text = self.line_text(raw.line);
                self.imports.push(ImportDep {
                    path: ImportPath {
                        segments: expanded,
                        glob: raw.glob,
                    },
                    target,
                    line: raw.line,
                    text,
                });
            }
        }
    }

    fn visit_path(&mut self, node: &'ast SynPath) {
        if node.leading_colon.is_none() {
            let segs: Vec<String> = node.segments.iter().map(|s| s.ident.to_string()).collect();
            if let Some((target, _)) =
                resolve_forbidden(self.provider, self.depth, &segs, self.reexports)
            {
                let line = node
                    .segments
                    .first()
                    .map_or(1, |s| s.ident.span().start().line);
                self.push_code_hit(line, target);
            }
        }
        visit::visit_path(self, node);
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        visit::visit_macro(self, node);
        self.scan_macro_tokens(node.tokens.clone());
    }
}

fn collect_deps(path: &str, src: &str, reexports: &ReexportMap) -> Result<FileDeps, syn::Error> {
    if is_generated(src) {
        return Ok(FileDeps::default());
    }
    let Some((provider, depth)) = provider_of(path) else {
        return Ok(FileDeps::default());
    };
    let file = syn::parse_file(src)?;
    let lines: Vec<&str> = src.lines().collect();
    let mut check = FolderCheck {
        provider,
        depth,
        lines: &lines,
        reexports,
        imports: Vec::new(),
        code_hits: Vec::new(),
    };
    check.visit_file(&file);
    Ok(FileDeps {
        imports: check.imports,
        code_hits: check.code_hits,
    })
}

fn added_hits(before: &[DepHit], after: &[DepHit]) -> Vec<DepHit> {
    let mut remaining =
        before
            .iter()
            .fold(BTreeMap::<(&str, &str), usize>::new(), |mut acc, hit| {
                *acc.entry((hit.target.as_str(), hit.text.as_str()))
                    .or_default() += 1;
                acc
            });
    after
        .iter()
        .filter(|hit| {
            let key = (hit.target.as_str(), hit.text.as_str());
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

fn reexports_at_rev(store: &FileStore, rev: &str) -> ReexportMap {
    store
        .at_rev(rev, CORE_LIB_RS)
        .and_then(|src| parse_reexports(src).ok())
        .unwrap_or_default()
}

fn reexports_after(root: &Path, head: Option<&str>, store: &FileStore) -> Result<ReexportMap> {
    match store.after(root, head, CORE_LIB_RS)? {
        Some(src) => Ok(parse_reexports(&src)?),
        None => Ok(ReexportMap::new()),
    }
}

fn deps_at_rev(store: &FileStore, rev: &str, path: &str, reexports: &ReexportMap) -> FileDeps {
    store
        .at_rev(rev, path)
        .and_then(|src| collect_deps(path, src, reexports).ok())
        .unwrap_or_default()
}

fn deps_after(
    root: &Path,
    head: Option<&str>,
    path: &str,
    store: &FileStore,
    reexports: &ReexportMap,
) -> Result<FileDeps> {
    match store.after(root, head, path)? {
        Some(src) => Ok(collect_deps(path, &src, reexports)?),
        None => Ok(FileDeps::default()),
    }
}

struct RawFolderFile {
    path: String,
    before: FileDeps,
    after: FileDeps,
}

#[derive(Default)]
struct FolderAllowance {
    imports: ImportSet,
    code_pool: BTreeMap<(String, String), usize>,
}

fn accumulate_revert_deps(
    revert: &RevertDiff,
    store: &FileStore,
    by_provider: &mut BTreeMap<&'static str, FolderAllowance>,
) {
    let parent_re = reexports_at_rev(store, &revert.parent);
    let sha_re = reexports_at_rev(store, &revert.sha);
    let mut parent_code: BTreeMap<&'static str, Vec<DepHit>> = BTreeMap::new();
    let mut sha_code: BTreeMap<&'static str, Vec<DepHit>> = BTreeMap::new();
    for file in &revert.files {
        if let Some((prov, p)) = file
            .old_path
            .as_deref()
            .and_then(|p| provider_of(p).map(|(prov, _)| (prov, p)))
        {
            let deps = deps_at_rev(store, &revert.parent, p, &parent_re);
            let entry = by_provider.entry(prov).or_default();
            deps.imports
                .iter()
                .for_each(|i| entry.imports.insert(&i.path));
            parent_code.entry(prov).or_default().extend(deps.code_hits);
        }
        if let Some((prov, p)) = file
            .new_path
            .as_deref()
            .and_then(|p| provider_of(p).map(|(prov, _)| (prov, p)))
        {
            let deps = deps_at_rev(store, &revert.sha, p, &sha_re);
            sha_code.entry(prov).or_default().extend(deps.code_hits);
        }
    }
    for (prov, p_hits) in parent_code {
        let s_hits = sha_code.remove(prov).unwrap_or_default();
        let entry = by_provider.entry(prov).or_default();
        for hit in added_hits(&s_hits, &p_hits) {
            *entry.code_pool.entry((hit.target, hit.text)).or_default() += 1;
        }
    }
}

fn collect_revert_allowances(
    reverts: &[RevertDiff],
    store: &FileStore,
) -> BTreeMap<&'static str, FolderAllowance> {
    let mut by_provider = BTreeMap::new();
    for revert in reverts {
        accumulate_revert_deps(revert, store, &mut by_provider);
    }
    by_provider
}

struct FolderScanCtx<'a> {
    root: &'a Path,
    base: &'a str,
    head: Option<&'a str>,
    store: &'a FileStore,
    base_re: &'a ReexportMap,
    head_re: &'a ReexportMap,
}

fn scan_one_folder_change(
    ctx: &FolderScanCtx<'_>,
    file: &ChangedFile,
) -> Result<Vec<(&'static str, RawFolderFile)>> {
    let old_info = file
        .old_path
        .as_deref()
        .and_then(|p| provider_of(p).map(|(prov, _)| (prov, p)));
    let new_info = file
        .new_path
        .as_deref()
        .and_then(|p| provider_of(p).map(|(prov, _)| (prov, p)));
    match (old_info, new_info) {
        (Some((op, old_p)), Some((np, new_p))) if op == np => Ok(vec![(
            np,
            RawFolderFile {
                path: new_p.to_string(),
                before: deps_at_rev(ctx.store, ctx.base, old_p, ctx.base_re),
                after: deps_after(ctx.root, ctx.head, new_p, ctx.store, ctx.head_re)?,
            },
        )]),
        (old_pair, new_pair) => {
            let removed = old_pair.map(|(op, old_p)| {
                (
                    op,
                    RawFolderFile {
                        path: old_p.to_string(),
                        before: deps_at_rev(ctx.store, ctx.base, old_p, ctx.base_re),
                        after: FileDeps::default(),
                    },
                )
            });
            let created = match new_pair {
                Some((np, new_p)) => Some((
                    np,
                    RawFolderFile {
                        path: new_p.to_string(),
                        before: FileDeps::default(),
                        after: deps_after(ctx.root, ctx.head, new_p, ctx.store, ctx.head_re)?,
                    },
                )),
                None => None,
            };
            Ok(removed.into_iter().chain(created).collect())
        }
    }
}

fn scan_folder_files(
    root: &Path,
    base: &str,
    head: Option<&str>,
    files: &[ChangedFile],
    store: &FileStore,
) -> Result<BTreeMap<&'static str, Vec<RawFolderFile>>> {
    let base_re = reexports_at_rev(store, base);
    let head_re = reexports_after(root, head, store)?;
    let ctx = FolderScanCtx {
        root,
        base,
        head,
        store,
        base_re: &base_re,
        head_re: &head_re,
    };
    files.iter().try_fold(
        BTreeMap::<&'static str, Vec<RawFolderFile>>::new(),
        |mut by_folder, file| {
            for (prov, entry) in scan_one_folder_change(&ctx, file)? {
                by_folder.entry(prov).or_default().push(entry);
            }
            Ok(by_folder)
        },
    )
}

fn filter_reverted_code(
    added: Vec<DepHit>,
    pool: &mut BTreeMap<(String, String), usize>,
) -> (Vec<DepHit>, usize) {
    let mut kept = Vec::new();
    let mut restored = 0usize;
    for hit in added {
        let key = (hit.target.clone(), hit.text.clone());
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

fn format_file_delta(d: &FileDelta, show_code: bool) -> Vec<String> {
    let mut lines: BTreeMap<usize, (Vec<String>, String)> = BTreeMap::new();
    for imp in &d.new_imports {
        let entry = lines
            .entry(imp.line)
            .or_insert_with(|| (Vec::new(), imp.text.clone()));
        entry.0.push(format!("crate::{}", imp.target));
    }
    if show_code && d.code_after > d.code_before {
        for hit in &d.added_code {
            let entry = lines
                .entry(hit.line)
                .or_insert_with(|| (Vec::new(), hit.text.clone()));
            entry.0.push(format!("crate::{}", hit.target));
        }
    }
    if lines.is_empty() {
        return Vec::new();
    }
    let header = format!(
        "    {} (new imports: {}, code uses: {} -> {})",
        d.path,
        d.new_imports.len(),
        d.code_before,
        d.code_after
    );
    let shown = lines.iter().take(10).map(|(line, (targets, text))| {
        format!("      {}:{line} [{}]: {text}", d.path, targets.join(", "))
    });
    let overflow = lines
        .len()
        .checked_sub(10)
        .filter(|&n| n > 0)
        .map(|n| format!("      ... and {n} more line(s)"));
    std::iter::once(header)
        .chain(shown)
        .chain(overflow)
        .collect()
}

fn evaluate_folder(
    provider: &str,
    files: Vec<RawFolderFile>,
    mut allowance: FolderAllowance,
) -> Option<String> {
    for f in &files {
        for imp in &f.before.imports {
            allowance.imports.insert(&imp.path);
        }
    }
    let mut restored_code = 0usize;
    let deltas: Vec<FileDelta> = files
        .into_iter()
        .map(|f| {
            let new_imports = f
                .after
                .imports
                .into_iter()
                .filter(|imp| !allowance.imports.is_covered(&imp.path))
                .collect();
            let raw_added = added_hits(&f.before.code_hits, &f.after.code_hits);
            let (added_code, restored) = filter_reverted_code(raw_added, &mut allowance.code_pool);
            restored_code += restored;
            FileDelta {
                path: f.path,
                code_before: f.before.code_hits.len(),
                code_after: f.after.code_hits.len(),
                new_imports,
                added_code,
            }
        })
        .collect();
    let code_before: usize = deltas.iter().map(|d| d.code_before).sum();
    let code_after: usize = deltas.iter().map(|d| d.code_after).sum();
    let new_imports: usize = deltas.iter().map(|d| d.new_imports.len()).sum();
    let net_code = code_after
        .saturating_sub(restored_code)
        .saturating_sub(code_before);
    (new_imports > 0 || net_code > 0).then(|| {
        let header = format!(
            "  {CORE_PREFIX}{provider}/ (new imports: {new_imports}, code uses: {code_before} -> {code_after})"
        );
        let show_code = net_code > 0;
        std::iter::once(header)
            .chain(deltas.iter().flat_map(|d| format_file_delta(d, show_code)))
            .collect::<Vec<_>>()
            .join("\n")
    })
}

pub fn check(root: &Path, base_rev: Option<&str>, head_rev: Option<&str>) -> Result<()> {
    let Some(base) = resolve_base(root, base_rev, head_rev)? else {
        println!("check-provider-deps: no origin/main or main to diff against, skipped");
        return Ok(());
    };
    let files = changed_rust_files(root, &base, head_rev)?;
    let reverts = revert_diffs(root, &base, head_rev)?;
    let mut specs = collect_specs(&base, head_rev, &files, &reverts, |p| {
        provider_of(p).is_some()
    });
    specs.push((base.clone(), CORE_LIB_RS.to_string()));
    if let Some(h) = head_rev {
        specs.push((h.to_string(), CORE_LIB_RS.to_string()));
    }
    for revert in &reverts {
        specs.push((revert.parent.clone(), CORE_LIB_RS.to_string()));
        specs.push((revert.sha.clone(), CORE_LIB_RS.to_string()));
    }
    let store = FileStore::load(root, &specs)?;
    let by_folder = scan_folder_files(root, &base, head_rev, &files, &store)?;
    let mut allowances = collect_revert_allowances(&reverts, &store);
    let count: usize = by_folder.values().map(Vec::len).sum();
    let failures: Vec<String> = by_folder
        .into_iter()
        .filter_map(|(provider, folder_files)| {
            let allowance = allowances.remove(provider).unwrap_or_default();
            evaluate_folder(provider, folder_files, allowance)
        })
        .collect();
    if !failures.is_empty() {
        bail!(
            "check-provider-deps: provider folder(s) added disallowed dependencies on shared core modules or \
             another provider. Pass it in as an argument, or move the shared part to neutral code:\n{}",
            failures.join("\n")
        );
    }
    println!(
        "check-provider-deps: {} changed provider Rust file(s) since {} add no disallowed dependencies",
        count,
        crate::git::short(root, &base)
    );
    Ok(())
}
