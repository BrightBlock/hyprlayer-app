# Rust style: functional first

All Rust code reaches for the functional form first.

- **Expressions over statements.** `match` / `if let` / `if` as values, not if/else
  chains that assign a `let mut`.
- **Option/Result combinators** (`map`, `and_then`, `ok_or`, `unwrap_or_else`, `filter`,
  `zip`, `?`) over nested if/else and `is_some()` followed by `unwrap`.
- **Iterator chains** (`map`, `filter`, `filter_map`, `fold`, `any`, `all`, `find`,
  `collect`) over index loops and push-into-a-`mut Vec` loops.
- **Immutable by default.** `let mut` only where a value really mutates.
- **Small pure functions** over long imperative blocks.
- **Exception:** a plain loop or early return is fine when the functional form reads
  worse: an async loop with `.await`s, a complex `break`. Readability beats cleverness.

## Examples

Push loop → iterator chain (`crates/hyprlayer-core/src/gitops.rs`, `list_branches`):

```rust
// before
let mut names = Vec::new();
for branch in branches.flatten() {
    let (branch, _kind) = branch;
    if let Ok(Some(name)) = branch.name() {
        if name.ends_with("/HEAD") {
            continue;
        }
        names.push(name.to_string());
    }
}

// after
let mut names: Vec<String> = branches
    .flatten()
    .filter_map(|(branch, _)| branch.name().ok().flatten().map(str::to_string))
    .filter(|name| !name.ends_with("/HEAD"))
    .collect();
```

Fallible loop → `collect::<Result<_>>` (`crates/hyprlayer-core/src/gitops.rs`, `discard_files`):

```rust
// before
let mut picked = Vec::new();
for rel in included_paths(&repo, rels) {
    safe_join(worktree, &rel)?;
    if let Some(c) = changes.iter().find(|c| c.path == rel) {
        picked.push(c);
    }
}

// after
let picked: Vec<&Change> = included_paths(&repo, rels)
    .map(|rel| {
        safe_join(worktree, &rel)?;
        Ok(changes.iter().find(|c| c.path == rel))
    })
    .collect::<Result<Vec<_>>>()?
    .into_iter()
    .flatten()
    .collect();
```

`is_some()` branch → combinator (`crates/hyprlayer-core/src/gitops.rs`, `worktree_git_status`):

```rust
// before
let change = if c.copied_from.is_some() { "copied" } else { change };

// after
let change = c.copied_from.as_ref().map_or(change, |_| "copied");
```
