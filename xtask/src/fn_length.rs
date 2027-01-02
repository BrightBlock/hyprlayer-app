use crate::diff::{
    ChangedFile, FileStore, RevertDiff, changed_rust_files, collect_specs, is_generated,
    normalize_path, resolve_base, revert_diffs,
};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::path::Path;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Block, Expr, ImplItemFn, ItemFn, ItemImpl, ItemMod, ItemTrait, Stmt, TraitItemFn};

const MAX_LINES: usize = 100;
const FLAT_MATCH_MAX_ARM_LINES: usize = 15;
const BODY_SIMILARITY_PERCENT: usize = 60;
const SKIP_PREFIXES: &[&str] = &["crates/hyprlayer-e2e/", "crates/hyprlayer-verify/"];

#[derive(Debug, Clone)]
struct FnInfo {
    file_id: Option<usize>,
    path: String,
    scope: String,
    name: String,
    start_line: usize,
    lines: usize,
    flat_match: bool,
    body: BTreeMap<String, usize>,
    body_len: usize,
}

#[derive(Debug, Clone)]
struct BaseFn {
    info: FnInfo,
    changed: bool,
}

struct Collector<'a> {
    file_id: Option<usize>,
    path: &'a str,
    src_lines: Vec<&'a str>,
    scopes: Vec<String>,
    fns: Vec<FnInfo>,
}

impl<'a> Collector<'a> {
    fn new(file_id: Option<usize>, path: &'a str, src: &'a str) -> Self {
        Self {
            file_id,
            path,
            src_lines: src.lines().collect(),
            scopes: Vec::new(),
            fns: Vec::new(),
        }
    }

    fn record(&mut self, name: String, fn_line: usize, block: &Block) {
        let open_line = block.brace_token.span.open().start().line;
        let close_line = block.brace_token.span.close().end().line;
        let lines = close_line.saturating_sub(open_line) + 1;
        let inner = self
            .src_lines
            .get(open_line..close_line.saturating_sub(1))
            .unwrap_or(&[]);
        let (body, body_len) = count_body_lines(inner);
        self.fns.push(FnInfo {
            file_id: self.file_id,
            path: self.path.to_string(),
            scope: self.scopes.join("::"),
            name,
            start_line: fn_line,
            lines,
            flat_match: is_flat_match(block),
            body,
            body_len,
        });
    }
}

fn count_body_lines(lines: &[&str]) -> (BTreeMap<String, usize>, usize) {
    lines.iter().fold(
        (BTreeMap::new(), 0usize),
        |(mut counts, total), raw| match raw.trim() {
            "" => (counts, total),
            trimmed => {
                *counts.entry(trimmed.to_string()).or_default() += 1;
                (counts, total + 1)
            }
        },
    )
}

fn compact_tokens<T: quote::ToTokens>(item: &T) -> String {
    item.to_token_stream()
        .to_string()
        .split_whitespace()
        .collect::<String>()
}

fn expr_lines(expr: &Expr) -> usize {
    let span = expr.span();
    span.end().line.saturating_sub(span.start().line) + 1
}

fn is_flat_arm_expr(expr: &Expr, allow_nested_match: bool) -> bool {
    if expr_lines(expr) <= FLAT_MATCH_MAX_ARM_LINES {
        return true;
    }
    match expr {
        Expr::Match(m) if allow_nested_match && !m.arms.is_empty() => {
            m.arms.iter().all(|arm| is_flat_arm_expr(&arm.body, false))
        }
        _ => false,
    }
}

fn is_flat_match(block: &Block) -> bool {
    let [stmt] = block.stmts.as_slice() else {
        return false;
    };
    let expr = match stmt {
        Stmt::Expr(Expr::Match(m), _) => Some(m),
        Stmt::Expr(Expr::Return(ret), _) => match ret.expr.as_deref() {
            Some(Expr::Match(m)) => Some(m),
            _ => None,
        },
        _ => None,
    };
    expr.is_some_and(|m| {
        !m.arms.is_empty() && m.arms.iter().all(|arm| is_flat_arm_expr(&arm.body, true))
    })
}

impl<'ast> Visit<'ast> for Collector<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        self.scopes.push(node.ident.to_string());
        visit::visit_item_mod(self, node);
        self.scopes.pop();
    }

    fn visit_item_trait(&mut self, node: &'ast ItemTrait) {
        self.scopes.push(format!("trait {}", node.ident));
        visit::visit_item_trait(self, node);
        self.scopes.pop();
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        let self_ty = compact_tokens(&node.self_ty);
        let label = match &node.trait_ {
            Some((_, path, _)) => format!("impl {} for {self_ty}", compact_tokens(path)),
            None => format!("impl {self_ty}"),
        };
        self.scopes.push(label);
        visit::visit_item_impl(self, node);
        self.scopes.pop();
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        let name = node.sig.ident.to_string();
        self.record(
            name.clone(),
            node.sig.fn_token.span.start().line,
            &node.block,
        );
        self.scopes.push(name);
        visit::visit_block(self, &node.block);
        self.scopes.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        let name = node.sig.ident.to_string();
        self.record(
            name.clone(),
            node.sig.fn_token.span.start().line,
            &node.block,
        );
        self.scopes.push(name);
        visit::visit_block(self, &node.block);
        self.scopes.pop();
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        let Some(block) = &node.default else {
            return;
        };
        let name = node.sig.ident.to_string();
        self.record(name.clone(), node.sig.fn_token.span.start().line, block);
        self.scopes.push(name);
        visit::visit_block(self, block);
        self.scopes.pop();
    }
}

fn should_skip(path: &str) -> bool {
    let norm = normalize_path(path);
    SKIP_PREFIXES.iter().any(|p| norm.starts_with(p))
}

fn collect_fns(file_id: Option<usize>, path: &str, src: &str) -> Result<Vec<FnInfo>, syn::Error> {
    if is_generated(src) {
        return Ok(Vec::new());
    }
    let file = syn::parse_file(src)?;
    let mut collector = Collector::new(file_id, path, src);
    collector.visit_file(&file);
    Ok(collector.fns)
}

fn display_fn(info: &FnInfo) -> String {
    if info.scope.is_empty() {
        info.name.clone()
    } else {
        format!("{}::{}", info.scope, info.name)
    }
}

fn body_similarity(base: &FnInfo, cand: &FnInfo) -> Option<usize> {
    if cand.body_len == 0 {
        return None;
    }
    let common: usize = cand
        .body
        .iter()
        .map(|(line, &count)| base.body.get(line).copied().unwrap_or(0).min(count))
        .sum();
    (common * 100 >= cand.body_len * BODY_SIMILARITY_PERCENT)
        .then_some(common * 10_000 / cand.body_len)
}

fn mark_changed(old_fns: Vec<FnInfo>, new_fns: &[FnInfo]) -> Vec<BaseFn> {
    let mut matched = vec![false; new_fns.len()];
    old_fns
        .into_iter()
        .map(|old| {
            let unchanged = new_fns.iter().enumerate().find_map(|(i, new)| {
                (!matched[i]
                    && new.name == old.name
                    && new.scope == old.scope
                    && new.lines == old.lines
                    && new.body == old.body)
                    .then_some(i)
            });
            if let Some(i) = unchanged {
                matched[i] = true;
            }
            BaseFn {
                info: old,
                changed: unchanged.is_none(),
            }
        })
        .collect()
}

struct ScanState {
    base_pool: Vec<BaseFn>,
    candidates: Vec<FnInfo>,
    parse_errors: Vec<String>,
    file_ids_by_new_path: BTreeMap<String, usize>,
}

fn read_new_fns(
    root: &Path,
    head: Option<&str>,
    file_id: usize,
    path: &str,
    store: &FileStore,
) -> Result<std::result::Result<Vec<FnInfo>, String>> {
    let Some(src) = store.after(root, head, path)? else {
        return Ok(Ok(Vec::new()));
    };
    Ok(collect_fns(Some(file_id), path, &src)
        .map_err(|err| format!("{path}: failed to parse Rust ({err})")))
}

struct FileScanCtx<'a> {
    root: &'a Path,
    base: &'a str,
    head: Option<&'a str>,
    store: &'a FileStore,
}

fn scan_one_file(
    ctx: &FileScanCtx<'_>,
    file_id: usize,
    file: &ChangedFile,
    state: &mut ScanState,
) -> Result<()> {
    let old_fns = file
        .old_path
        .as_deref()
        .filter(|p| !should_skip(p))
        .and_then(|p| ctx.store.at_rev(ctx.base, p).map(|src| (p, src)))
        .and_then(|(p, src)| collect_fns(Some(file_id), p, src).ok())
        .unwrap_or_default();
    let new_fns = match file.new_path.as_deref().filter(|p| !should_skip(p)) {
        Some(p) => {
            state
                .file_ids_by_new_path
                .insert(normalize_path(p), file_id);
            match read_new_fns(ctx.root, ctx.head, file_id, p, ctx.store)? {
                Ok(fns) => fns,
                Err(msg) => {
                    state.parse_errors.push(msg);
                    return Ok(());
                }
            }
        }
        None => Vec::new(),
    };
    state.base_pool.extend(mark_changed(old_fns, &new_fns));
    state.candidates.extend(
        new_fns
            .into_iter()
            .filter(|f| f.lines > MAX_LINES && !f.flat_match),
    );
    Ok(())
}

fn scan_files(
    root: &Path,
    base: &str,
    head: Option<&str>,
    files: &[ChangedFile],
    store: &FileStore,
) -> Result<ScanState> {
    let ctx = FileScanCtx {
        root,
        base,
        head,
        store,
    };
    let mut state = ScanState {
        base_pool: Vec::new(),
        candidates: Vec::new(),
        parse_errors: Vec::new(),
        file_ids_by_new_path: BTreeMap::new(),
    };
    for (file_id, file) in files.iter().enumerate() {
        scan_one_file(&ctx, file_id, file, &mut state)?;
    }
    Ok(state)
}

fn merge_revert_fn(pool: &mut Vec<BaseFn>, restored: FnInfo) {
    let upgrade = pool.iter_mut().find(|entry| {
        entry.info.path == restored.path
            && entry.info.name == restored.name
            && (body_similarity(&entry.info, &restored).is_some()
                || body_similarity(&restored, &entry.info).is_some())
    });
    match upgrade {
        Some(entry) if restored.lines > entry.info.lines => {
            entry.info.lines = restored.lines;
            entry.info.body = restored.body;
            entry.info.body_len = restored.body_len;
            entry.changed = true;
        }
        Some(_) => {}
        None => pool.push(BaseFn {
            info: restored,
            changed: true,
        }),
    }
}

fn apply_one_revert(
    revert: &RevertDiff,
    store: &FileStore,
    file_ids: &BTreeMap<String, usize>,
    base_pool: &mut Vec<BaseFn>,
) {
    let parent_fns: Vec<FnInfo> = revert
        .files
        .iter()
        .filter_map(|f| f.old_path.as_deref().filter(|p| !should_skip(p)))
        .filter_map(|p| store.at_rev(&revert.parent, p).map(|src| (p, src)))
        .filter_map(|(p, src)| collect_fns(file_ids.get(&normalize_path(p)).copied(), p, src).ok())
        .flatten()
        .filter(|f| f.lines > MAX_LINES && !f.flat_match)
        .collect();
    let sha_fns: Vec<FnInfo> = revert
        .files
        .iter()
        .filter_map(|f| f.new_path.as_deref().filter(|p| !should_skip(p)))
        .filter_map(|p| store.at_rev(&revert.sha, p).map(|src| (p, src)))
        .filter_map(|(p, src)| collect_fns(None, p, src).ok())
        .flatten()
        .collect();
    let mut sha_used = vec![false; sha_fns.len()];
    for pf in parent_fns {
        let kept = sha_fns.iter().enumerate().find_map(|(i, sf)| {
            (!sha_used[i] && sf.lines >= pf.lines && body_similarity(sf, &pf).is_some())
                .then_some(i)
        });
        match kept {
            Some(i) => sha_used[i] = true,
            None => merge_revert_fn(base_pool, pf),
        }
    }
}

fn apply_reverts(
    reverts: &[RevertDiff],
    store: &FileStore,
    file_ids: &BTreeMap<String, usize>,
    base_pool: &mut Vec<BaseFn>,
) {
    for revert in reverts {
        apply_one_revert(revert, store, file_ids, base_pool);
    }
}

struct MatchPair {
    score: usize,
    same_scope: bool,
    len_diff: usize,
    cand_idx: usize,
    base_idx: usize,
}

fn claim_matches(
    candidates: &[FnInfo],
    base_pool: &[BaseFn],
    cand_claimed: &mut [bool],
    base_claimed: &mut [bool],
    require_ge: bool,
    eligible: impl Fn(&FnInfo, &BaseFn) -> bool,
) -> Vec<(usize, usize)> {
    let base_ro: &[bool] = base_claimed;
    let eligible = &eligible;
    let mut pairs: Vec<MatchPair> = candidates
        .iter()
        .enumerate()
        .filter(|(ci, _)| !cand_claimed[*ci])
        .flat_map(|(ci, cand)| {
            base_pool
                .iter()
                .enumerate()
                .filter(move |(bi, base)| {
                    !base_ro[*bi]
                        && eligible(cand, base)
                        && (!require_ge || base.info.lines >= cand.lines)
                })
                .filter_map(move |(bi, base)| {
                    let score = body_similarity(&base.info, cand)?;
                    Some(MatchPair {
                        score,
                        same_scope: base.info.scope == cand.scope,
                        len_diff: base.info.lines.abs_diff(cand.lines),
                        cand_idx: ci,
                        base_idx: bi,
                    })
                })
        })
        .collect();
    pairs.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.same_scope.cmp(&a.same_scope))
            .then_with(|| a.len_diff.cmp(&b.len_diff))
            .then_with(|| a.cand_idx.cmp(&b.cand_idx))
            .then_with(|| a.base_idx.cmp(&b.base_idx))
    });
    let mut chosen = Vec::new();
    for pair in pairs {
        if !cand_claimed[pair.cand_idx] && !base_claimed[pair.base_idx] {
            cand_claimed[pair.cand_idx] = true;
            base_claimed[pair.base_idx] = true;
            chosen.push((pair.cand_idx, pair.base_idx));
        }
    }
    chosen
}

fn evaluate(candidates: &[FnInfo], base_pool: &[BaseFn]) -> Vec<String> {
    let mut cand_claimed = vec![false; candidates.len()];
    let mut base_claimed = vec![false; base_pool.len()];
    let same_file_name = |c: &FnInfo, b: &BaseFn| {
        c.file_id.is_some() && c.file_id == b.info.file_id && c.name == b.info.name
    };
    let changed_base = |_: &FnInfo, b: &BaseFn| b.changed;

    claim_matches(
        candidates,
        base_pool,
        &mut cand_claimed,
        &mut base_claimed,
        true,
        same_file_name,
    );
    claim_matches(
        candidates,
        base_pool,
        &mut cand_claimed,
        &mut base_claimed,
        true,
        changed_base,
    );

    let grew_same = claim_matches(
        candidates,
        base_pool,
        &mut cand_claimed,
        &mut base_claimed,
        false,
        same_file_name,
    );
    let grew_moved = claim_matches(
        candidates,
        base_pool,
        &mut cand_claimed,
        &mut base_claimed,
        false,
        changed_base,
    );

    let format_growth = |prefix: &str, ci: usize, bi: usize| {
        let cand = &candidates[ci];
        let old = &base_pool[bi].info;
        format!(
            "{}:{}: {prefix}{} grew from {} to {} lines (limit {MAX_LINES})",
            cand.path,
            cand.start_line,
            display_fn(cand),
            old.lines,
            cand.lines
        )
    };
    grew_same
        .into_iter()
        .map(|(ci, bi)| format_growth("fn ", ci, bi))
        .chain(
            grew_moved
                .into_iter()
                .map(|(ci, bi)| format_growth("moved fn ", ci, bi)),
        )
        .chain(
            candidates
                .iter()
                .enumerate()
                .filter(|(ci, _)| !cand_claimed[*ci])
                .map(|(_, cand)| {
                    format!(
                        "{}:{}: new fn {} is {} lines (limit {MAX_LINES})",
                        cand.path,
                        cand.start_line,
                        display_fn(cand),
                        cand.lines
                    )
                }),
        )
        .collect()
}

pub fn check(root: &Path, base_rev: Option<&str>, head_rev: Option<&str>) -> Result<()> {
    let Some(base) = resolve_base(root, base_rev, head_rev)? else {
        println!("check-fn-length: no origin/main or main to diff against, skipped");
        return Ok(());
    };
    let files = changed_rust_files(root, &base, head_rev)?;
    let reverts = revert_diffs(root, &base, head_rev)?;
    let specs = collect_specs(&base, head_rev, &files, &reverts, |p| !should_skip(p));
    let store = FileStore::load(root, &specs)?;
    let checked = files
        .iter()
        .filter(|f| f.new_path.as_deref().is_some_and(|p| !should_skip(p)))
        .count();
    let mut state = scan_files(root, &base, head_rev, &files, &store)?;
    apply_reverts(
        &reverts,
        &store,
        &state.file_ids_by_new_path,
        &mut state.base_pool,
    );
    let mut hits = state.parse_errors;
    hits.extend(evaluate(&state.candidates, &state.base_pool));
    hits.sort();
    if !hits.is_empty() {
        bail!(
            "check-fn-length: {} function(s) exceed {MAX_LINES} lines or grew past {MAX_LINES} lines. Split \
             into small pure functions that return values (leave any long function you touch shorter):\n  {}",
            hits.len(),
            hits.join("\n  ")
        );
    }
    println!(
        "check-fn-length: {} changed Rust file(s) since {} keep functions within {MAX_LINES} lines",
        checked,
        crate::git::short(root, &base)
    );
    Ok(())
}
