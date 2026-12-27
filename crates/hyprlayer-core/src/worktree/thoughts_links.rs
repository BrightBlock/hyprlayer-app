use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{BackendConfig, EffectiveConfig};
use crate::error::{CoreError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkStatus {
    Ok,
    Unsupported,
    Broken,
}

fn expected_targets(effective: &EffectiveConfig, home: &Path) -> Option<Vec<(String, PathBuf)>> {
    let (repos_dir, global_dir) = match &effective.backend {
        BackendConfig::Git(g) => (g.repos_dir.as_str(), g.global_dir.as_str()),
        BackendConfig::Obsidian(o) => (o.repos_dir.as_str(), o.global_dir.as_str()),
        _ => return None,
    };
    let root = effective.backend.thoughts_root(home)?;
    let mapped = effective.mapped_name.as_deref()?;

    let repo_tree = root
        .join(if repos_dir.is_empty() {
            "repos"
        } else {
            repos_dir
        })
        .join(mapped);
    let global_tree = root.join(if global_dir.is_empty() {
        "global"
    } else {
        global_dir
    });

    let mut targets = Vec::with_capacity(3);
    if !effective.user.is_empty() {
        targets.push((effective.user.clone(), repo_tree.join(&effective.user)));
    }
    targets.push(("shared".to_string(), repo_tree.join("shared")));
    targets.push(("global".to_string(), global_tree));
    Some(targets)
}

pub fn provision_thoughts(
    worktree: &Path,
    effective: &EffectiveConfig,
    home: &Path,
) -> Result<LinkStatus> {
    if !effective.backend.kind().uses_filesystem()
        || effective.backend.thoughts_root(home).is_none()
    {
        return Ok(LinkStatus::Unsupported);
    }
    if effective.mapped_name.is_none() {
        return Err(CoreError::OutputParse {
            program: "provision_thoughts".into(),
            detail: "main repository is not mapped in the hyprlayer config".into(),
        });
    }
    if effective.user.is_empty() {
        return Err(CoreError::OutputParse {
            program: "provision_thoughts".into(),
            detail: "hyprlayer config has no user".into(),
        });
    }
    let Some(targets) = expected_targets(effective, home) else {
        return Ok(LinkStatus::Unsupported);
    };

    let thoughts_dir = worktree.join(super::THOUGHTS_DIR);
    std::fs::create_dir_all(&thoughts_dir)?;
    for (name, target) in &targets {
        std::fs::create_dir_all(target)?;
        link_dir(target, &thoughts_dir.join(name))?;
    }

    Ok(check_thoughts(worktree, effective, home))
}

pub fn broken_thoughts_links(repo: &Path, effective: &EffectiveConfig, home: &Path) -> Vec<String> {
    let thoughts_dir = repo.join(super::THOUGHTS_DIR);
    match expected_targets(effective, home) {
        Some(targets) => targets
            .into_iter()
            .filter(|(name, target)| !links_to(&thoughts_dir.join(name), target))
            .map(|(name, _)| name)
            .collect(),
        None => {
            let mut expected = vec!["shared".to_string(), "global".to_string()];
            if !effective.user.is_empty() {
                expected.insert(0, effective.user.clone());
            }
            expected
                .into_iter()
                .filter(|name| !thoughts_dir.join(name).exists())
                .collect()
        }
    }
}

fn links_to(link: &Path, target: &Path) -> bool {
    match (std::fs::canonicalize(link), std::fs::canonicalize(target)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn check_thoughts(worktree: &Path, effective: &EffectiveConfig, home: &Path) -> LinkStatus {
    if !effective.backend.kind().uses_filesystem() {
        return LinkStatus::Unsupported;
    }
    if broken_thoughts_links(worktree, effective, home).is_empty() {
        LinkStatus::Ok
    } else {
        LinkStatus::Broken
    }
}

fn link_dir(target: &Path, link: &Path) -> Result<()> {
    match std::fs::symlink_metadata(link) {
        Ok(meta) if meta.is_symlink() => remove_existing_link(link, &meta)?,
        Ok(_) => std::fs::remove_dir(link).map_err(|_| CoreError::NotesInTheWay {
            path: link.to_path_buf(),
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        symlink_or_junction(target, link).map_err(CoreError::from)
    }
}

#[cfg(windows)]
pub(super) fn symlink_or_junction(target: &Path, link: &Path) -> std::io::Result<()> {
    match std::os::windows::fs::symlink_dir(target, link) {
        Err(e) if e.raw_os_error() == Some(1314) => junction::create(target, link),
        made => made,
    }
}

#[cfg(unix)]
pub(crate) fn remove_existing_link(link: &Path, meta: &std::fs::Metadata) -> Result<()> {
    if meta.is_dir() {
        std::fs::remove_dir_all(link)?;
    } else {
        std::fs::remove_file(link)?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn remove_existing_link(link: &Path, meta: &std::fs::Metadata) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    let attrs = meta.file_attributes();
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            std::fs::remove_dir(link)?;
        } else {
            std::fs::remove_file(link)?;
        }
    } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        std::fs::remove_dir_all(link)?;
    } else {
        std::fs::remove_file(link)?;
    }
    Ok(())
}

pub fn add_worktree_mapping(
    config_path: &Path,
    worktree: &Path,
    mapped_name: &str,
    profile: Option<&str>,
) -> Result<()> {
    edit_mappings(config_path, |mappings| {
        let key = worktree.display().to_string();
        let value = match profile {
            Some(p) => serde_json::json!({ "repo": mapped_name, "profile": p }),
            None => serde_json::Value::String(mapped_name.to_string()),
        };
        mappings.insert(key, value);
    })
}

pub fn remove_worktree_mapping(config_path: &Path, worktree: &Path) -> Result<()> {
    edit_mappings(config_path, |mappings| {
        mappings.remove(&worktree.display().to_string());
    })
}

fn edit_mappings(
    config_path: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<()> {
    crate::config::edit_config(config_path, |root| {
        let mappings = root
            .get_mut("thoughts")
            .and_then(|t| t.get_mut("repoMappings"))
            .and_then(|v| v.as_object_mut())
            .ok_or_else(|| CoreError::OutputParse {
                program: "config edit".into(),
                detail: "config has no thoughts.repoMappings object".into(),
            })?;
        edit(mappings);
        Ok(())
    })
}
