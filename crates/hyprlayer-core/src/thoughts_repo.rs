use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{CoreError, Result};
use crate::gitops::git_err;
use crate::index::fold;
use crate::process::Exec;
use crate::repos::{RepoPathStatus, classify_repo_path, commit_empty_initial, unreadable_repo};

const GITIGNORE: &str = "# OS files\n.DS_Store\nThumbs.db\n\n# Editor files\n\
                         .vscode/\n.idea/\n*.swp\n*.swo\n*~\n\n# Temporary files\n*.tmp\n*.bak\n";

const KEEP: &str = ".gitkeep";

// WHY: the CLI knows a clone of notes by these, since Git leaves empty folders out of it.
const SYNC_COMMITS: &[&str] = &[
    "Sync thoughts - ",
    "Auto-sync with commit: ",
    "Initial thoughts repository setup",
];

const SYSTEM_FILES: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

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

// WHY: `hyprlayer thoughts init` refuses any other root, so nothing may be set up or linked there.
pub fn refuse_foreign(root: &Path, repos_dir: &str, global_dir: &str, cloned: bool) -> Result<()> {
    let repo = git2::Repository::open(root).map_err(|_| {
        unreadable_repo(root).unwrap_or_else(|| CoreError::NotAGitRepo {
            path: root.display().to_string(),
        })
    })?;
    let own = [
        dir_or_default(repos_dir, "repos"),
        dir_or_default(global_dir, "global"),
    ];
    let missing: Vec<&str> = own
        .into_iter()
        .filter(|dir| !root.join(dir).is_dir())
        .collect();
    let missing = match missing[..] {
        [] => return Ok(()),
        [_] if has_sync_commit(&repo) => return Ok(()),
        _ if is_effectively_empty(root, &[]) => return Ok(()),
        [one] => format!("`{one}` folder"),
        _ => format!("`{}` folders", missing.join("` and `")),
    };
    refuse_missing(root, &own.map(|dir| root.join(dir)))?;
    Err(CoreError::NotAThoughtsRepo {
        path: root.to_path_buf(),
        missing,
        cloned,
    })
}

fn has_sync_commit(repo: &git2::Repository) -> bool {
    let Ok(mut commits) = repo.revwalk() else {
        return false;
    };
    commits.push_head().is_ok()
        && commits.map_while(|id| id.ok()).any(|id| {
            repo.find_commit(id).is_ok_and(|commit| {
                SYNC_COMMITS
                    .iter()
                    .any(|start| commit.message_bytes().starts_with(start.as_bytes()))
            })
        })
}

fn dir_or_default<'a>(configured: &'a str, fallback: &'a str) -> &'a str {
    if configured.is_empty() {
        fallback
    } else {
        configured
    }
}

pub fn refuse_missing(root: &Path, to_create: &[PathBuf]) -> Result<()> {
    if to_create.iter().all(|folder| folder.is_dir()) {
        return Ok(());
    }
    let unreadable = |e: git2::Error| CoreError::NotesUnreadable {
        path: root.to_path_buf(),
        reason: e.message().to_string(),
    };
    let repo = match git2::Repository::open(root) {
        Err(e) if e.code() == git2::ErrorCode::NotFound => return Ok(()),
        opened => opened.map_err(unreadable)?,
    };
    let head = match repo.head() {
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => return Ok(()),
        head => head
            .and_then(|head| head.peel_to_tree())
            .map_err(unreadable)?,
    };
    let missing: Vec<PathBuf> = to_create
        .iter()
        .filter_map(|folder| topmost_missing(root, folder).transpose())
        .map(|missing| missing.map(|folder| folded(&folder)))
        .collect::<Result<_>>()?;
    if missing.is_empty() {
        return Ok(());
    }
    let synced = repo
        .diff_tree_to_tree(None, Some(&head), None)
        .map_err(unreadable)?;
    let expected: Vec<(PathBuf, &PathBuf)> = synced
        .deltas()
        .filter_map(|note| note.new_file().path_bytes())
        .map(|note| PathBuf::from(String::from_utf8_lossy(note).into_owned()))
        .filter_map(|note| {
            let spelled = folded(&note);
            let folder = missing.iter().find(|folder| spelled.starts_with(folder))?;
            Some((note, folder))
        })
        .collect();
    if expected.is_empty() {
        return Ok(());
    }
    let index = repo.index().map_err(|e| match git_err("git2 index", e) {
        CoreError::SparseIndexUnsupported => CoreError::NotesSparseIndex {
            path: root.to_path_buf(),
        },
        e => CoreError::NotesUnreadable {
            path: root.to_path_buf(),
            reason: e.to_string(),
        },
    })?;
    let is_lost = |note: &Path| !root.join(note).exists() && !left_out(&index, note);
    match expected.iter().find(|(note, _)| is_lost(note)) {
        None => Ok(()),
        Some((note, folder)) => Err(CoreError::NotesMissing {
            root: root.to_path_buf(),
            folder: note
                .iter()
                .take(folder.iter().count())
                .map(|part| part.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
        }),
    }
}

fn topmost_missing(root: &Path, folder: &Path) -> Result<Option<PathBuf>> {
    match std::fs::metadata(folder) {
        Ok(found) if found.is_dir() => return Ok(None),
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(cant_read(folder, &e)),
        _ => {}
    }
    let Ok(mut missing) = folder.strip_prefix(root) else {
        return Ok(None);
    };
    while let Some(above) = missing.parent().filter(|above| *above != Path::new("")) {
        if !holds_nothing(&root.join(above))? {
            break;
        }
        missing = above;
    }
    Ok(Some(missing.to_path_buf()))
}

fn holds_nothing(folder: &Path) -> Result<bool> {
    let names = std::fs::read_dir(folder).and_then(|entries| {
        entries
            .map(|entry| Ok(entry?.file_name()))
            .collect::<std::io::Result<Vec<_>>>()
    });
    match names {
        Ok(names) => Ok(names.iter().all(|name| {
            SYSTEM_FILES
                .iter()
                .any(|sys| name.eq_ignore_ascii_case(sys))
        })),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(cant_read(folder, &e)),
    }
}

fn cant_read(folder: &Path, e: &std::io::Error) -> CoreError {
    CoreError::NotesUnreadable {
        path: folder.to_path_buf(),
        reason: e.to_string(),
    }
}

// WHY: a folder that is gone can't be asked how its disk spelled it.
fn folded(path: &Path) -> PathBuf {
    path.iter().map(fold).collect()
}

fn left_out(index: &git2::Index, note: &Path) -> bool {
    index.get_path(note, 0).is_some_and(|entry| {
        git2::IndexEntryExtendedFlag::from_bits_truncate(entry.flags_extended).is_skip_worktree()
    })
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
    let repos = root.join(dir_or_default(repos_dir, "repos"));
    let global = root.join(dir_or_default(global_dir, "global"));
    let mut dirs = vec![repos, global.join("shared")];
    let user = user.trim();
    if !user.is_empty() {
        dirs.push(global.join(user));
    }
    let to_fill: Vec<PathBuf> = dirs
        .iter()
        .filter(|dir| holds_nothing(dir).unwrap_or(true))
        .map(|dir| dir.join(KEEP))
        .collect();
    let notes = root.to_path_buf();
    tokio::task::spawn_blocking(move || refuse_missing(&notes, &to_fill))
        .await
        .map_err(|e| CoreError::Io(std::io::Error::other(e)))??;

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
