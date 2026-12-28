use std::path::{Path, PathBuf};

use hyprlayer_models::MergeMethod;
use serde::{Deserialize, Serialize};

use crate::branch_prefix::BranchPrefix;
use crate::error::{CoreError, Result};

pub const HYPRLAYER_DIR: &str = ".hyprlayer";
pub const SETTINGS_FILE: &str = "settings.toml";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct RepoSettings {
    pub worktree: WorktreeSettings,
    pub scripts: ScriptSettings,
    pub branches: BranchSettings,
    pub goals: GoalRepoSettings,
    pub merge: MergeSettings,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct MergeSettings {
    method: String,
}

impl MergeSettings {
    pub fn method(&self) -> MergeMethod {
        match self.method.as_str() {
            "merge" => MergeMethod::Merge,
            "rebase" => MergeMethod::Rebase,
            _ => MergeMethod::Squash,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct WorktreeSettings {
    pub copy: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct ScriptSettings {
    pub setup: String,
    pub run: String,
    pub archive: String,
    // WHY: absent means an app that predates it wrote the rest, so saving leaves it alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct BranchSettings {
    pub prefixes: Vec<BranchPrefix>,
}

/// Commands a goal sheet proposes for this repo; nothing in the app writes them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct GoalRepoSettings {
    pub checks: Vec<String>,
}

pub fn settings_path(repo: &Path) -> PathBuf {
    repo.join(HYPRLAYER_DIR).join(SETTINGS_FILE)
}

fn checked_settings_path(repo: &Path) -> Result<PathBuf> {
    let dir = repo.join(HYPRLAYER_DIR);
    if std::fs::symlink_metadata(&dir)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(CoreError::InvalidPath {
            path: dir.display().to_string(),
        });
    }
    Ok(settings_path(repo))
}

pub fn read(repo: &Path) -> Result<RepoSettings> {
    let path = checked_settings_path(repo)?;
    match std::fs::read_to_string(&path) {
        Ok(raw) => toml::from_str(&raw).map_err(|e| CoreError::RepoSettingsParse {
            path,
            message: e.to_string(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RepoSettings::default()),
        Err(e) => Err(CoreError::Io(e)),
    }
}

fn edit_settings_doc(
    repo: &Path,
    edit: impl FnOnce(&mut toml_edit::DocumentMut, &Path) -> Result<()>,
) -> Result<()> {
    let path = checked_settings_path(repo)?;
    let mut doc = match std::fs::read_to_string(&path) {
        Ok(raw) => {
            raw.parse::<toml_edit::DocumentMut>()
                .map_err(|e| CoreError::RepoSettingsParse {
                    path: path.clone(),
                    message: e.to_string(),
                })?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => toml_edit::DocumentMut::new(),
        Err(e) => return Err(CoreError::Io(e)),
    };

    edit(&mut doc, &path)?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, doc.to_string())?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn set_worktree_copy(repo: &Path, patterns: &[String]) -> Result<()> {
    edit_settings_doc(repo, |doc, _path| {
        let mut arr = toml_edit::Array::new();
        for p in patterns {
            arr.push(p.as_str());
        }
        doc["worktree"]["copy"] = toml_edit::value(arr);
        Ok(())
    })
}

pub fn set_scripts(repo: &Path, scripts: &ScriptSettings) -> Result<()> {
    edit_settings_doc(repo, |doc, path| {
        let table = doc
            .entry("scripts")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_mut()
            .ok_or_else(|| CoreError::RepoSettingsParse {
                path: path.to_path_buf(),
                message: "[scripts] is not a table".to_string(),
            })?;
        table.set_implicit(false);
        table["setup"] = toml_edit::value(scripts.setup.as_str());
        table["run"] = toml_edit::value(scripts.run.as_str());
        table["archive"] = toml_edit::value(scripts.archive.as_str());
        if let Some(check) = &scripts.check {
            table["check"] = toml_edit::value(check.as_str());
        }
        Ok(())
    })
}

pub fn set_merge_method(repo: &Path, method: MergeMethod) -> Result<()> {
    let word = match method {
        MergeMethod::Squash => "squash",
        MergeMethod::Merge => "merge",
        MergeMethod::Rebase => "rebase",
    };
    edit_settings_doc(repo, |doc, path| {
        let table = doc
            .entry("merge")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_mut()
            .ok_or_else(|| CoreError::RepoSettingsParse {
                path: path.to_path_buf(),
                message: "[merge] is not a table".to_string(),
            })?;
        table["method"] = toml_edit::value(word);
        Ok(())
    })
}

pub fn set_branch_prefixes(repo: &Path, prefixes: &[BranchPrefix]) -> Result<()> {
    edit_settings_doc(repo, |doc, path| {
        let table = doc
            .entry("branches")
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_mut()
            .ok_or_else(|| CoreError::RepoSettingsParse {
                path: path.to_path_buf(),
                message: "[branches] is not a table".to_string(),
            })?;
        table.set_implicit(false);
        let mut aot = toml_edit::ArrayOfTables::new();
        for p in prefixes {
            let mut t = toml_edit::Table::new();
            t["label"] = toml_edit::value(p.label.as_str());
            t["prefix"] = toml_edit::value(p.prefix.as_str());
            let mut kw = toml_edit::Array::new();
            for k in &p.keywords {
                kw.push(k.as_str());
            }
            t["keywords"] = toml_edit::value(kw);
            aot.push(t);
        }
        table["prefixes"] = toml_edit::Item::ArrayOfTables(aot);
        Ok(())
    })
}
