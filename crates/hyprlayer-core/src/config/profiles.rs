use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

use super::{BackendConfig, DEFAULT_THOUGHTS_REPO, GitConfig, ThoughtsConfig};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThoughtsProfile {
    pub name: Option<String>,
    pub backend_kind: String,
    pub thoughts_repo: Option<String>,
    pub repos_dir: Option<String>,
    pub global_dir: Option<String>,
    pub folders: Vec<String>,
    pub folders_error: Option<String>,
}

pub fn list_profiles(thoughts: &ThoughtsConfig, home: &Path) -> Vec<ThoughtsProfile> {
    let mut out = vec![profile_entry(None, &thoughts.backend, home)];
    let mut names: Vec<&String> = thoughts.profiles.keys().collect();
    names.sort();
    out.extend(
        names
            .into_iter()
            .map(|n| profile_entry(Some(n.clone()), &thoughts.profiles[n].backend, home)),
    );
    out
}

pub fn bootstrap_default_profile(home: &Path) -> ThoughtsProfile {
    profile_entry(
        None,
        &BackendConfig::Git(GitConfig::standard(DEFAULT_THOUGHTS_REPO)),
        home,
    )
}

fn profile_entry(name: Option<String>, backend: &BackendConfig, home: &Path) -> ThoughtsProfile {
    let dirs = backend.tree_dirs();
    let (folders, folders_error) = existing_folders(backend, home);
    ThoughtsProfile {
        name,
        backend_kind: backend.kind().as_str().to_string(),
        thoughts_repo: display_root(backend),
        repos_dir: dirs.map(|(repos, _)| repos.to_string()),
        global_dir: dirs.map(|(_, global)| global.to_string()),
        folders,
        folders_error,
    }
}

fn display_root(backend: &BackendConfig) -> Option<String> {
    match backend {
        BackendConfig::Git(g) if !g.thoughts_repo.is_empty() => Some(g.thoughts_repo.clone()),
        BackendConfig::Obsidian(o) if !o.vault_path.is_empty() => {
            Some(match o.vault_subpath.as_deref().filter(|s| !s.is_empty()) {
                Some(sub) => format!("{}/{sub}", o.vault_path.trim_end_matches('/')),
                None => o.vault_path.clone(),
            })
        }
        _ => None,
    }
}

fn existing_folders(backend: &BackendConfig, home: &Path) -> (Vec<String>, Option<String>) {
    let (Some(root), Some((repos_dir, _))) = (backend.thoughts_root(home), backend.tree_dirs())
    else {
        return (Vec::new(), None);
    };
    if repos_dir.is_empty() {
        return (Vec::new(), None);
    }
    let dir = root.join(repos_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), None),
        Err(e) => return (Vec::new(), Some(format!("{}: {e}", dir.display()))),
    };
    let mut folders: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    folders.sort_by_key(|n| n.to_lowercase());
    (folders, None)
}

pub fn get_profile(thoughts: &ThoughtsConfig, name: &str, home: &Path) -> Option<ThoughtsProfile> {
    thoughts
        .profiles
        .get(name)
        .map(|p| profile_entry(Some(name.to_string()), &p.backend, home))
}

pub fn validate_profile_name(name: &str) -> Result<()> {
    let invalid = |detail: String| CoreError::ProfileInvalid { detail };
    if name.is_empty() {
        return Err(invalid("a profile name is required".into()));
    }
    if name == "default" {
        return Err(invalid(
            "\"default\" is the built-in default backend. Pick another name".into(),
        ));
    }
    if name.starts_with("__") {
        return Err(invalid(
            "profile names starting with \"__\" are reserved".into(),
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(invalid(format!(
            "profile name {name:?} may only use letters, digits, '.', '-' and '_'"
        )));
    }
    Ok(())
}
