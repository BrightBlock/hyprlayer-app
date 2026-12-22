use std::path::{Path, PathBuf};

use crate::config::{BackendConfig, BackendKind, HyprlayerConfig};

#[derive(Debug, Clone, PartialEq)]
pub struct ThoughtsRoot {
    pub root: PathBuf,
    pub repos_dir: String,
    pub global_dir: String,
    pub backend: BackendKind,
    pub profile: Option<String>,
}

pub fn thoughts_roots(config: &HyprlayerConfig, home: &Path) -> Vec<ThoughtsRoot> {
    let Some(thoughts) = config.thoughts.as_ref() else {
        return Vec::new();
    };

    let mut roots: Vec<ThoughtsRoot> = Vec::new();
    let push = |root: Option<ThoughtsRoot>, roots: &mut Vec<ThoughtsRoot>| {
        if let Some(candidate) = root
            && !roots.iter().any(|r| r.root == candidate.root)
        {
            roots.push(candidate);
        }
    };

    push(root_for(&thoughts.backend, None, home), &mut roots);

    let mut names: Vec<&String> = thoughts.profiles.keys().collect();
    names.sort();
    for name in names {
        let profile = &thoughts.profiles[name];
        push(
            root_for(&profile.backend, Some(name.clone()), home),
            &mut roots,
        );
    }

    roots
}

fn root_for(backend: &BackendConfig, profile: Option<String>, home: &Path) -> Option<ThoughtsRoot> {
    if !backend.kind().uses_filesystem() {
        return None;
    }
    let root = backend.thoughts_root(home)?;
    let (repos_dir, global_dir) = match backend {
        BackendConfig::Git(g) => (g.repos_dir.as_str(), g.global_dir.as_str()),
        BackendConfig::Obsidian(o) => (o.repos_dir.as_str(), o.global_dir.as_str()),
        BackendConfig::Notion(_) | BackendConfig::Anytype(_) => return None,
    };
    Some(ThoughtsRoot {
        root,
        repos_dir: non_empty_or(repos_dir, "repos"),
        global_dir: non_empty_or(global_dir, "global"),
        backend: backend.kind(),
        profile,
    })
}

fn non_empty_or(value: &str, default: &str) -> String {
    if value.is_empty() {
        default.to_string()
    } else {
        value.to_string()
    }
}

pub(crate) struct RootCanon {
    pub(crate) root: ThoughtsRoot,
    pub(crate) canon: Option<PathBuf>,
}

pub(crate) fn canon_roots(roots: &[ThoughtsRoot]) -> Vec<RootCanon> {
    roots
        .iter()
        .map(|root| RootCanon {
            canon: std::fs::canonicalize(&root.root)
                .ok()
                .filter(|c| c != &root.root),
            root: root.clone(),
        })
        .collect()
}

// WHY: the index spells an id as its root plus one platform separator per part; the input's own spelling differs.
fn under(root: &Path, rel: &Path) -> PathBuf {
    rel.components()
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

pub(crate) fn rebase_onto_roots<'a>(
    roots: &'a [RootCanon],
    path: &Path,
) -> Option<(&'a ThoughtsRoot, PathBuf)> {
    let mut best: Option<(&ThoughtsRoot, PathBuf, usize)> = None;
    let mut consider = |root: &'a ThoughtsRoot, local: PathBuf, depth: usize| {
        if best.as_ref().is_none_or(|(_, _, d)| depth > *d) {
            best = Some((root, local, depth));
        }
    };
    for w in roots {
        if let Ok(rel) = path.strip_prefix(&w.root.root) {
            consider(
                &w.root,
                under(&w.root.root, rel),
                w.root.root.components().count(),
            );
        } else if let Some(canon) = &w.canon
            && let Ok(rel) = path.strip_prefix(canon)
        {
            consider(
                &w.root,
                under(&w.root.root, rel),
                canon.components().count(),
            );
        }
    }
    best.map(|(root, local, _)| (root, local))
}
