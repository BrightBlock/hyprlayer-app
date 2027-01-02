use crate::diff::{
    ChangedFile, is_generated, normalize_path, read_after, read_at_rev, resolve_base,
};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::path::Path;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Block, Expr, ImplItemFn, ItemFn, ItemImpl, ItemMod, ItemTrait, Stmt, TraitItemFn};

const MAX_LINES: usize = 100;
const FLAT_MATCH_MAX_ARM_LINES: usize = 15;
const SKIP_PREFIXES: &[&str] = &["crates/hyprlayer-e2e/", "crates/hyprlayer-verify/"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FnKey {
    scope: String,
    name: String,
    occurrence: usize,
}

#[derive(Debug, Clone)]
struct FnSpan {
    start_line: usize,
    lines: usize,
    flat_match: bool,
}

struct Collector {
    scopes: Vec<String>,
    counts: BTreeMap<(String, String), usize>,
    fns: BTreeMap<FnKey, FnSpan>,
}

impl Collector {
    fn new() -> Self {
        Self {
            scopes: Vec::new(),
            counts: BTreeMap::new(),
            fns: BTreeMap::new(),
        }
    }

    fn record(&mut self, name: String, fn_line: usize, block: &Block) {
        let end_line = block.brace_token.span.close().end().line;
        let lines = end_line.saturating_sub(fn_line) + 1;
        let scope = self.scopes.join("::");
        let occ = self
            .counts
            .entry((scope.clone(), name.clone()))
            .and_modify(|c| *c += 1)
            .or_insert(1);
        self.fns.insert(
            FnKey {
                scope,
                name,
                occurrence: *occ,
            },
            FnSpan {
                start_line: fn_line,
                lines,
                flat_match: is_flat_match(block),
            },
        );
    }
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

impl<'ast> Visit<'ast> for Collector {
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

fn collect_fns(src: &str) -> Result<BTreeMap<FnKey, FnSpan>, syn::Error> {
    if is_generated(src) {
        return Ok(BTreeMap::new());
    }
    let file = syn::parse_file(src)?;
    let mut collector = Collector::new();
    collector.visit_file(&file);
    Ok(collector.fns)
}

fn display_key(key: &FnKey) -> String {
    if key.scope.is_empty() {
        key.name.clone()
    } else {
        format!("{}::{}", key.scope, key.name)
    }
}

struct NewLongFn {
    path: String,
    key: FnKey,
    start_line: usize,
    lines: usize,
}

#[derive(Default)]
struct DiffScan {
    failures: Vec<String>,
    removed: BTreeMap<String, Vec<usize>>,
    unmatched_new: Vec<NewLongFn>,
}

fn scan_file(root: &Path, base: &str, head: Option<&str>, file: &ChangedFile, acc: &mut DiffScan) {
    let old_fns = file
        .old_path
        .as_deref()
        .filter(|p| !should_skip(p))
        .and_then(|p| read_at_rev(root, base, p))
        .and_then(|src| collect_fns(&src).ok())
        .unwrap_or_default();
    let new_path = file.new_path.as_deref().filter(|p| !should_skip(p));
    let new_fns = match new_path.and_then(|p| read_after(root, head, p).map(|src| (p, src))) {
        Some((p, src)) => match collect_fns(&src) {
            Ok(fns) => fns,
            Err(err) => {
                acc.failures
                    .push(format!("{p}: failed to parse Rust ({err})"));
                return;
            }
        },
        None => BTreeMap::new(),
    };
    for (key, span) in &old_fns {
        if !new_fns.contains_key(key) {
            acc.removed
                .entry(key.name.clone())
                .or_default()
                .push(span.lines);
        }
    }
    let Some(path) = new_path else {
        return;
    };
    for (key, span) in new_fns
        .into_iter()
        .filter(|(_, span)| span.lines > MAX_LINES && !span.flat_match)
    {
        match old_fns.get(&key) {
            Some(old) if span.lines <= old.lines => {}
            Some(old) => acc.failures.push(format!(
                "{path}:{}: fn {} grew from {} to {} lines (limit {MAX_LINES})",
                span.start_line,
                display_key(&key),
                old.lines,
                span.lines
            )),
            None => acc.unmatched_new.push(NewLongFn {
                path: path.to_string(),
                key,
                start_line: span.start_line,
                lines: span.lines,
            }),
        }
    }
}

fn resolve_moved(
    mut removed: BTreeMap<String, Vec<usize>>,
    mut unmatched: Vec<NewLongFn>,
) -> Vec<String> {
    for lengths in removed.values_mut() {
        lengths.sort_unstable();
    }
    unmatched.sort_by(|a, b| {
        a.lines
            .cmp(&b.lines)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start_line.cmp(&b.start_line))
    });
    let mut still_unmatched = Vec::new();
    for cand in unmatched {
        let matched = removed
            .get_mut(&cand.key.name)
            .and_then(|lens| {
                lens.iter()
                    .position(|&old| old >= cand.lines)
                    .map(|i| lens.remove(i))
            })
            .is_some();
        if !matched {
            still_unmatched.push(cand);
        }
    }
    still_unmatched
        .into_iter()
        .map(|cand| {
            let grown_from = removed.get_mut(&cand.key.name).and_then(|lens| {
                lens.iter()
                    .rposition(|&old| old > MAX_LINES)
                    .map(|i| lens.remove(i))
            });
            match grown_from {
                Some(old) => format!(
                    "{}:{}: moved fn {} grew from {old} to {} lines (limit {MAX_LINES})",
                    cand.path,
                    cand.start_line,
                    display_key(&cand.key),
                    cand.lines
                ),
                None => format!(
                    "{}:{}: new fn {} is {} lines (limit {MAX_LINES})",
                    cand.path,
                    cand.start_line,
                    display_key(&cand.key),
                    cand.lines
                ),
            }
        })
        .collect()
}

pub fn check(root: &Path, base_rev: Option<&str>, head_rev: Option<&str>) -> Result<()> {
    let Some(base) = resolve_base(root, base_rev, head_rev) else {
        println!("check-fn-length: no origin/main or main to diff against, skipped");
        return Ok(());
    };
    let files = crate::diff::changed_rust_files(root, &base, head_rev)?;
    let checked = files
        .iter()
        .filter(|f| f.new_path.as_deref().is_some_and(|p| !should_skip(p)))
        .count();
    let mut scan = DiffScan::default();
    for file in &files {
        scan_file(root, &base, head_rev, file, &mut scan);
    }
    let mut hits = scan.failures;
    hits.extend(resolve_moved(scan.removed, scan.unmatched_new));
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
