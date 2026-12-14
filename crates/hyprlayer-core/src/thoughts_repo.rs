use std::path::Path;
use std::time::Duration;

use crate::error::{CoreError, Result};
use crate::process::Exec;
use crate::repos::{RepoPathStatus, classify_repo_path, commit_empty_initial};

const GITIGNORE: &str = "# OS files\n.DS_Store\nThumbs.db\n\n# Editor files\n\
                         .vscode/\n.idea/\n*.swp\n*.swo\n*~\n\n# Temporary files\n*.tmp\n*.bak\n";

const KEEP: &str = ".gitkeep";

pub fn is_thoughts_repo(root: &Path, repos_dir: &str, global_dir: &str) -> bool {
    root.join(dir_or_default(repos_dir, "repos")).is_dir()
        && root.join(dir_or_default(global_dir, "global")).is_dir()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootState {
    Adoptable,
    Scaffoldable,
    Occupied,
    Bare,
}

const IGNORABLE: &[&str] = &[
    ".git",
    ".gitignore",
    ".gitattributes",
    ".DS_Store",
    "Thumbs.db",
    "README",
    "README.md",
    "README.txt",
    "LICENSE",
    "LICENSE.md",
    "LICENSE.txt",
];

fn is_effectively_empty(root: &Path, also_ignore: &[&str]) -> bool {
    match std::fs::read_dir(root) {
        Ok(entries) => !entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            !IGNORABLE
                .iter()
                .chain(also_ignore)
                .any(|ig| name.eq_ignore_ascii_case(ig))
        }),
        Err(_) => false,
    }
}

pub fn classify_root(root: &Path, repos_dir: &str, global_dir: &str) -> RootState {
    if !root.exists() {
        return RootState::Scaffoldable;
    }
    if classify_repo_path(root) == RepoPathStatus::Bare {
        return RootState::Bare;
    }
    if is_thoughts_repo(root, repos_dir, global_dir) {
        return RootState::Adoptable;
    }
    let own = [
        dir_or_default(repos_dir, "repos"),
        dir_or_default(global_dir, "global"),
    ];
    if is_effectively_empty(root, &own) {
        return RootState::Scaffoldable;
    }
    RootState::Occupied
}

fn dir_or_default<'a>(configured: &'a str, fallback: &'a str) -> &'a str {
    if configured.is_empty() {
        fallback
    } else {
        configured
    }
}

pub async fn scaffold(
    git: &Path,
    root: &Path,
    user: &str,
    repos_dir: &str,
    global_dir: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    std::fs::create_dir_all(root)?;

    let status = classify_repo_path(root);
    if status == RepoPathStatus::Bare {
        return Err(CoreError::OutputParse {
            program: "thoughts scaffold".into(),
            detail: format!(
                "{} is a bare git repository and has no working tree to scaffold",
                root.display()
            ),
        });
    }
    if status == RepoPathStatus::NonGit {
        let root_str = root.to_str().ok_or_else(|| CoreError::OutputParse {
            program: "git init".into(),
            detail: "thoughts repository path is not valid UTF-8".into(),
        })?;
        Exec::new(git)
            .args(["init", "-b", "main", root_str])
            .envs(overlay.iter().cloned())
            .timeout(Duration::from_secs(30))
            .run()
            .await?;
    }

    let repos = root.join(dir_or_default(repos_dir, "repos"));
    let global = root.join(dir_or_default(global_dir, "global"));
    let mut dirs = vec![repos, global.join("shared")];
    let user = user.trim();
    if !user.is_empty() {
        dirs.push(global.join(user));
    }
    for dir in &dirs {
        std::fs::create_dir_all(dir)?;
        let keep = dir.join(KEEP);
        if !keep.exists() {
            std::fs::write(&keep, "")?;
        }
    }

    let gitignore = root.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, GITIGNORE)?;
    }

    if classify_repo_path(root) == RepoPathStatus::Unborn {
        let root_str = root.to_str().ok_or_else(|| CoreError::OutputParse {
            program: "git add".into(),
            detail: "thoughts repository path is not valid UTF-8".into(),
        })?;
        Exec::new(git)
            .args(["-C", root_str, "add", "-A"])
            .envs(overlay.iter().cloned())
            .timeout(Duration::from_secs(30))
            .run()
            .await?;
        // Local, but the user's hooks and filters still resolve on `PATH`.
        commit_empty_initial(git, root, overlay).await?;
    }

    Ok(())
}
