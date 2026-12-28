use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedReport {
    pub copied: Vec<String>,
    pub missing: Vec<String>,
    pub errors: Vec<SeedError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    crate::gitops::is_confined(p).then_some(p)
}

#[derive(Clone, Copy)]
struct Into<'a> {
    worktree: &'a Path,
    kept: Option<&'a HashSet<PathBuf>>,
}

impl Into<'_> {
    fn copy(&self, src: &Path, rel: &Path) -> std::io::Result<bool> {
        if self
            .kept
            .is_some_and(|kept| rel.ancestors().any(|path| kept.contains(path)))
        {
            return Ok(false);
        }
        // WHY: names can ignore case, so a tracked link can sit here under another spelling.
        let inside = || rel.ancestors().filter(|path| !path.as_os_str().is_empty());
        if self.kept.is_some() && inside().any(|path| leads_elsewhere(&self.worktree.join(path))) {
            return Ok(false);
        }
        let dst = self.worktree.join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst).map(|_| true)
    }
}

fn leads_elsewhere(path: &Path) -> bool {
    path.is_symlink() || super::thoughts_links::is_junction(path)
}

fn copy_tree(repo: &Path, into: Into, dir_rel: &Path, report: &mut SeedReport) {
    let src_dir = repo.join(dir_rel);
    let walker = walkdir::WalkDir::new(&src_dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() > 0
                && e.file_type().is_dir()
                && let Some(name) = e.file_name().to_str()
                && (name == ".git" || name == ".hyprlayer")
            {
                return false;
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
        match into.copy(entry.path(), &file_rel) {
            Ok(true) => report.copied.push(file_rel.display().to_string()),
            Ok(false) => {}
            Err(e) => report.errors.push(SeedError {
                entry: file_rel.display().to_string(),
                message: e.to_string(),
            }),
        }
    }
}

pub fn seed_worktree(repo: &Path, worktree: &Path, patterns: &[String]) -> SeedReport {
    let into = Into {
        worktree,
        kept: None,
    };
    run(repo, Some(into), patterns)
}

pub fn seed_untracked(
    repo: &Path,
    worktree: &Path,
    patterns: &[String],
    tracked: &HashSet<PathBuf>,
) -> SeedReport {
    let into = Into {
        worktree,
        kept: Some(tracked),
    };
    run(repo, Some(into), patterns)
}

pub fn check_worktree_patterns(repo: &Path, patterns: &[String]) -> SeedReport {
    run(repo, None, patterns)
}

fn run(repo: &Path, dst: Option<Into>, patterns: &[String]) -> SeedReport {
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
                        Some(into) => copy_tree(repo, into, rel, &mut report),
                        None => report.copied.push(lit.to_string()),
                    },
                    Ok(_) => match dst {
                        Some(into) => match into.copy(&src, rel) {
                            Ok(true) => report.copied.push(lit.to_string()),
                            Ok(false) => {}
                            Err(e) => report.errors.push(SeedError {
                                entry: lit.to_string(),
                                message: e.to_string(),
                            }),
                        },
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
            if e.depth() > 0
                && e.file_type().is_dir()
                && let Some(name) = e.file_name().to_str()
                && (name == ".git" || name == ".hyprlayer")
            {
                return false;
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
                if let Some(into) = dst
                    && !already_copied
                {
                    let rel_str = file_rel.display().to_string();
                    match into.copy(entry.path(), &file_rel) {
                        Ok(copied) => {
                            report.copied.extend(copied.then_some(rel_str));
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

    for ge in &matchers {
        if !ge.hit {
            report.missing.push(ge.pattern.clone());
        }
    }

    report
}
