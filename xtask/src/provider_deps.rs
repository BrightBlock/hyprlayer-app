use crate::diff::{
    ChangedFile, is_generated, normalize_path, read_after, read_at_rev, resolve_base,
};
use anyhow::{Result, bail};
use proc_macro2::{TokenStream, TokenTree};
use std::collections::BTreeMap;
use std::path::Path;
use syn::visit::{self, Visit};
use syn::{ItemMod, ItemUse, Macro, Path as SynPath, UseTree};

const CORE_PREFIX: &str = "crates/hyprlayer-core/src/";
const PROVIDERS: &[&str] = &["claude", "codex", "opencode", "antigravity"];
const FORBIDDEN_MODULES: &[&str] = &[
    "runtime",
    "store",
    "settings",
    "index",
    "skills",
    "chat_agent",
];

#[derive(Debug, Clone)]
struct DepHit {
    line: usize,
    target: String,
    text: String,
}

struct FileDelta {
    path: String,
    before: usize,
    after: usize,
    added: Vec<DepHit>,
}

struct FolderCheck<'a> {
    provider: &'a str,
    depth: usize,
    lines: &'a [&'a str],
    hits: Vec<DepHit>,
}

fn provider_of(path: &str) -> Option<(&'static str, usize)> {
    let norm = normalize_path(path);
    let rel = norm.strip_prefix(CORE_PREFIX)?;
    let parts: Vec<&str> = rel.split('/').collect();
    let provider = PROVIDERS
        .iter()
        .copied()
        .find(|&p| parts.first() == Some(&p))?;
    let depth = match parts.last() {
        Some(&"mod.rs") => parts.len().saturating_sub(1),
        _ => parts.len(),
    };
    Some((provider, depth))
}

fn is_forbidden(provider: &str, module: &str) -> bool {
    FORBIDDEN_MODULES.contains(&module) || (PROVIDERS.contains(&module) && module != provider)
}

fn forbidden_root<'a>(provider: &str, depth: usize, segments: &'a [String]) -> Option<&'a str> {
    let target = match segments.first().map(String::as_str) {
        Some("crate") => segments.get(1).map(String::as_str),
        Some("super") => {
            let supers = segments
                .iter()
                .take_while(|s| s.as_str() == "super")
                .count();
            (supers == depth)
                .then(|| segments.get(supers).map(String::as_str))
                .flatten()
        }
        _ => None,
    }?;
    is_forbidden(provider, target).then_some(target)
}

impl<'a> FolderCheck<'a> {
    fn push_hit(&mut self, line: usize, target: &str) {
        let text = self
            .lines
            .get(line.saturating_sub(1))
            .copied()
            .unwrap_or_default()
            .trim()
            .to_string();
        self.hits.push(DepHit {
            line,
            target: target.to_string(),
            text,
        });
    }

    fn walk_use_tree(&mut self, tree: &UseTree, prefix: &mut Vec<String>) {
        match tree {
            UseTree::Path(p) => {
                prefix.push(p.ident.to_string());
                self.walk_use_tree(&p.tree, prefix);
                prefix.pop();
            }
            UseTree::Group(g) => {
                for item in &g.items {
                    self.walk_use_tree(item, prefix);
                }
            }
            UseTree::Name(n) => {
                prefix.push(n.ident.to_string());
                if let Some(target) = forbidden_root(self.provider, self.depth, prefix) {
                    let target = target.to_string();
                    self.push_hit(n.ident.span().start().line, &target);
                }
                prefix.pop();
            }
            UseTree::Rename(r) => {
                prefix.push(r.ident.to_string());
                if let Some(target) = forbidden_root(self.provider, self.depth, prefix) {
                    let target = target.to_string();
                    self.push_hit(r.ident.span().start().line, &target);
                }
                prefix.pop();
            }
            UseTree::Glob(g) => {
                if let Some(target) = forbidden_root(self.provider, self.depth, prefix) {
                    let target = target.to_string();
                    self.push_hit(g.star_token.span.start().line, &target);
                }
            }
        }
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
                    if let Some(target) = forbidden_root(self.provider, self.depth, &segs) {
                        self.push_hit(line, target);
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
        if node.leading_colon.is_none() {
            let mut prefix = Vec::new();
            self.walk_use_tree(&node.tree, &mut prefix);
        }
    }

    fn visit_path(&mut self, node: &'ast SynPath) {
        if node.leading_colon.is_none() {
            let segs: Vec<String> = node.segments.iter().map(|s| s.ident.to_string()).collect();
            if let Some(target) = forbidden_root(self.provider, self.depth, &segs) {
                let target = target.to_string();
                let line = node
                    .segments
                    .first()
                    .map_or(1, |s| s.ident.span().start().line);
                self.push_hit(line, &target);
            }
        }
        visit::visit_path(self, node);
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        visit::visit_macro(self, node);
        self.scan_macro_tokens(node.tokens.clone());
    }
}

fn collect_deps(path: &str, src: &str) -> Result<Vec<DepHit>, syn::Error> {
    if is_generated(src) {
        return Ok(Vec::new());
    }
    let Some((provider, depth)) = provider_of(path) else {
        return Ok(Vec::new());
    };
    let file = syn::parse_file(src)?;
    let lines: Vec<&str> = src.lines().collect();
    let mut check = FolderCheck {
        provider,
        depth,
        lines: &lines,
        hits: Vec::new(),
    };
    check.visit_file(&file);
    Ok(check.hits)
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

fn read_before_deps(root: &Path, base: &str, path: &str) -> Vec<DepHit> {
    read_at_rev(root, base, path)
        .and_then(|s| collect_deps(path, &s).ok())
        .unwrap_or_default()
}

fn read_after_deps(root: &Path, head: Option<&str>, path: &str) -> Result<Vec<DepHit>> {
    match read_after(root, head, path) {
        Some(s) => Ok(collect_deps(path, &s)?),
        None => Ok(Vec::new()),
    }
}

fn file_entries(
    root: &Path,
    base: &str,
    head: Option<&str>,
    file: &ChangedFile,
) -> Result<Vec<(&'static str, FileDelta)>> {
    let old_info = file
        .old_path
        .as_deref()
        .and_then(|p| provider_of(p).map(|(prov, _)| (prov, p)));
    let new_info = file
        .new_path
        .as_deref()
        .and_then(|p| provider_of(p).map(|(prov, _)| (prov, p)));
    match (old_info, new_info) {
        (Some((op, old_p)), Some((np, new_p))) if op == np => {
            let before = read_before_deps(root, base, old_p);
            let after = read_after_deps(root, head, new_p)?;
            let added = if after.len() > before.len() {
                added_hits(&before, &after)
            } else {
                Vec::new()
            };
            Ok(vec![(
                np,
                FileDelta {
                    path: new_p.to_string(),
                    before: before.len(),
                    after: after.len(),
                    added,
                },
            )])
        }
        (old_pair, new_pair) => {
            let removed = old_pair.map(|(op, old_p)| {
                let before = read_before_deps(root, base, old_p);
                (
                    op,
                    FileDelta {
                        path: old_p.to_string(),
                        before: before.len(),
                        after: 0,
                        added: Vec::new(),
                    },
                )
            });
            let created = match new_pair {
                Some((np, new_p)) => {
                    let after = read_after_deps(root, head, new_p)?;
                    Some((
                        np,
                        FileDelta {
                            path: new_p.to_string(),
                            before: 0,
                            after: after.len(),
                            added: after,
                        },
                    ))
                }
                None => None,
            };
            Ok(removed.into_iter().chain(created).collect())
        }
    }
}

fn evaluate_changes(
    root: &Path,
    base: &str,
    head: Option<&str>,
    files: &[ChangedFile],
) -> Result<BTreeMap<&'static str, Vec<FileDelta>>> {
    files.iter().try_fold(
        BTreeMap::<&'static str, Vec<FileDelta>>::new(),
        |mut by_folder, file| {
            for (provider, delta) in file_entries(root, base, head, file)? {
                by_folder.entry(provider).or_default().push(delta);
            }
            Ok(by_folder)
        },
    )
}

fn format_file_delta(d: &FileDelta) -> Vec<String> {
    let header = format!(
        "    {} (+{}: {} -> {})",
        d.path,
        d.after - d.before,
        d.before,
        d.after
    );
    let lines = d.added.iter().fold(
        BTreeMap::<usize, (Vec<&str>, &str)>::new(),
        |mut acc, hit| {
            let entry = acc
                .entry(hit.line)
                .or_insert_with(|| (Vec::new(), hit.text.as_str()));
            entry.0.push(hit.target.as_str());
            acc
        },
    );
    let shown = lines.iter().take(10).map(|(line, (targets, text))| {
        format!(
            "      {}:{line} [crate::{}]: {text}",
            d.path,
            targets.join(", crate::")
        )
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

pub fn check(root: &Path, base_rev: Option<&str>, head_rev: Option<&str>) -> Result<()> {
    let Some(base) = resolve_base(root, base_rev, head_rev) else {
        println!("check-provider-deps: no origin/main or main to diff against, skipped");
        return Ok(());
    };
    let files = crate::diff::changed_rust_files(root, &base, head_rev)?;
    let by_folder = evaluate_changes(root, &base, head_rev, &files)?;
    let failures: Vec<String> = by_folder
        .iter()
        .filter_map(|(provider, deltas)| {
            let before: usize = deltas.iter().map(|d| d.before).sum();
            let after: usize = deltas.iter().map(|d| d.after).sum();
            (after > before).then(|| {
                let header = format!(
                    "  {CORE_PREFIX}{provider}/ (+{}: {before} -> {after})",
                    after - before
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
            })
        })
        .collect();
    if !failures.is_empty() {
        bail!(
            "check-provider-deps: provider folder(s) added disallowed dependencies on shared core modules or \
             another provider. Pass it in as an argument, or move the shared part to neutral code:\n{}",
            failures.join("\n")
        );
    }
    let count: usize = by_folder.values().map(Vec::len).sum();
    println!(
        "check-provider-deps: {} changed provider Rust file(s) since {} add no disallowed dependencies",
        count,
        crate::git::short(root, &base)
    );
    Ok(())
}
