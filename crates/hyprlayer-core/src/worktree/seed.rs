use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct SeedReport {
    pub copied: Vec<String>,
    pub missing: Vec<String>,
    pub errors: Vec<SeedError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct SeedError {
    pub entry: String,
    pub message: String,
}

const MAX_VISITED: usize = 50_000;

fn is_glob(p: &str) -> bool {
    p.contains(['*', '?', '[', '{'])
}

fn safe_rel(rel: &str) -> Option<&Path> {
    let p = Path::new(rel);
    let bad = p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::Prefix(_)
            )
        });
    (!bad).then_some(p)
}

fn copy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst).map(|_| ())
}

fn copy_tree(repo: &Path, worktree: &Path, dir_rel: &Path, report: &mut SeedReport) {
    let src_dir = repo.join(dir_rel);
    let walker = walkdir::WalkDir::new(&src_dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() > 0 && e.file_type().is_dir() {
                if let Some(name) = e.file_name().to_str() {
                    if name == ".git" || name == ".hyprlayer" {
                        return false;
                    }
                }
            }
            true
        });

    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                report.errors.push(SeedError {
                    entry: dir_rel.display().to_string(),
                    message: e.to_string(),
                });
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }

        let file_rel = match entry.path().strip_prefix(repo) {
            Ok(r) => r.to_path_buf(),
            Err(_) => continue,
        };
        let dst = worktree.join(&file_rel);
        match copy_file(entry.path(), &dst) {
            Ok(_) => report.copied.push(file_rel.display().to_string()),
            Err(e) => report.errors.push(SeedError {
                entry: file_rel.display().to_string(),
                message: e.to_string(),
            }),
        }
    }
}

pub fn seed_worktree(repo: &Path, worktree: &Path, patterns: &[String]) -> SeedReport {
    run(repo, Some(worktree), patterns)
}

pub fn check_worktree_patterns(repo: &Path, patterns: &[String]) -> SeedReport {
    run(repo, None, patterns)
}

fn run(repo: &Path, dst: Option<&Path>, patterns: &[String]) -> SeedReport {
    let mut report = SeedReport::default();
    if patterns.is_empty() {
        return report;
    }

    let (literals, glob_pats): (Vec<&str>, Vec<&str>) = patterns
        .iter()
        .map(String::as_str)
        .partition(|p| !is_glob(p));

    for lit in &literals {
        match safe_rel(lit) {
            None => report.errors.push(SeedError {
                entry: lit.to_string(),
                message: "unsafe or absolute path".into(),
            }),
            Some(rel) => {
                let src = repo.join(rel);
                match src.symlink_metadata() {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        report.missing.push(lit.to_string());
                    }
                    Err(e) => report.errors.push(SeedError {
                        entry: lit.to_string(),
                        message: e.to_string(),
                    }),
                    Ok(meta) if meta.is_dir() => match dst {
                        Some(worktree) => copy_tree(repo, worktree, rel, &mut report),
                        None => report.copied.push(lit.to_string()),
                    },
                    Ok(_) => match dst {
                        Some(worktree) => {
                            let out = worktree.join(rel);
                            match copy_file(&src, &out) {
                                Ok(_) => report.copied.push(lit.to_string()),
                                Err(e) => report.errors.push(SeedError {
                                    entry: lit.to_string(),
                                    message: e.to_string(),
                                }),
                            }
                        }
                        None => report.copied.push(lit.to_string()),
                    },
                }
            }
        }
    }

    if glob_pats.is_empty() {
        return report;
    }

    struct GlobEntry {
        pattern: String,
        matcher: globset::GlobMatcher,
        hit: bool,
    }

    let mut matchers: Vec<GlobEntry> = Vec::new();
    for pat in &glob_pats {
        match globset::Glob::new(pat) {
            Ok(g) => matchers.push(GlobEntry {
                pattern: pat.to_string(),
                matcher: g.compile_matcher(),
                hit: false,
            }),
            Err(e) => report.errors.push(SeedError {
                entry: pat.to_string(),
                message: e.to_string(),
            }),
        }
    }

    let walker = walkdir::WalkDir::new(repo)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() > 0 && e.file_type().is_dir() {
                if let Some(name) = e.file_name().to_str() {
                    if name == ".git" || name == ".hyprlayer" {
                        return false;
                    }
                }
            }
            true
        });

    for (idx, entry) in walker.enumerate() {
        if idx >= MAX_VISITED {
            tracing::warn!("worktree seed: glob walk truncated at {MAX_VISITED} entries");
            break;
        }
        if dst.is_none() && matchers.iter().all(|ge| ge.hit) {
            break;
        }

        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        if !entry.file_type().is_file() {
            continue;
        }

        let file_rel: PathBuf = match entry.path().strip_prefix(repo) {
            Ok(r) => r.to_path_buf(),
            Err(_) => continue,
        };

        let mut already_copied = false;
        for ge in matchers.iter_mut() {
            if ge.matcher.is_match(&file_rel) {
                ge.hit = true;
                if let Some(worktree) = dst {
                    if !already_copied {
                        let rel_str = file_rel.display().to_string();
                        let out = worktree.join(&file_rel);
                        match copy_file(entry.path(), &out) {
                            Ok(_) => {
                                report.copied.push(rel_str);
                                already_copied = true;
                            }
                            Err(e) => {
                                report.errors.push(SeedError {
                                    entry: rel_str,
                                    message: e.to_string(),
                                });
                                already_copied = true;
                            }
                        }
                    }
                }
            }
        }
    }

    for ge in &matchers {
        if !ge.hit {
            report.missing.push(ge.pattern.clone());
        }
    }

    report
}
