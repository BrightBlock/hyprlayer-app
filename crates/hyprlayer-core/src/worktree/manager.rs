use std::collections::BTreeMap;
use std::ffi::OsString;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::process::Exec;
use crate::process::binaries::BinaryResolver;

use super::notes_guard;
use super::thoughts_links::{LinkStatus, remove_existing_link};

const MOVE_RETRY_BACKOFFS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

pub const ARCHIVE_SUBDIR: &str = "archived-contexts";

pub fn archive_dir_for(project_repo: &Path, slug: &str) -> PathBuf {
    project_repo.join(ARCHIVE_SUBDIR).join(slug)
}

pub fn ensure_archive_excluded(project_repo: &Path) -> std::io::Result<()> {
    let exclude = project_repo.join(".git").join("info").join("exclude");
    let Some(parent) = exclude.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent)?;
    let needle = format!("/{}/", ARCHIVE_SUBDIR);
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == needle) {
        return Ok(());
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&format!(
        "# hyprlayer: hide archived worktrees from git status\n{needle}\n"
    ));
    std::fs::write(&exclude, next)
}

pub struct CreateSpec {
    pub project_repo: PathBuf,
    pub mapped_name: String,
    pub title: String,
    pub base_override: Option<String>,
    pub branch_prefix: String,
    pub mode: CreateMode,
    pub hooks: Hooks,
}

/// Whether checking out the new worktree may run `post-checkout` hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hooks {
    Run,
    /// A trusted hook still runs in the new worktree, so it can hand off to files there (husky,
    /// pre-commit, a `hook.*.command` in config). For a worktree whose files a Lead chose.
    Skip,
}

#[derive(Debug, Clone)]
pub enum CreateMode {
    Isolated,
    Existing { branch: String },
    InPlace { branch: String },
    Attached { branch: String, path: PathBuf },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedWorktree {
    pub path: String,
    pub branch: String,
    pub slug: String,
    pub base_branch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeStatus {
    pub exists: bool,
    pub branch: Option<String>,
    pub dirty: u32,
    pub additions: u32,
    pub deletions: u32,
    pub untracked: u32,
    pub base: Divergence,
    pub upstream: Option<Upstream>,
    pub unpushed: u32,
    pub thoughts: LinkStatus,
    pub unreadable: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Divergence {
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Upstream {
    pub name: String,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovePolicy {
    Safe,
    ForceDiscard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchCleanup {
    Keep,
    /// `git branch -d`, which refuses a branch whose commits exist nowhere else.
    SafeLocal,
    /// `git branch -D` and the remote branch.
    Force,
}

/// What an archived worktree holds; `None` where it could not be read.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ArchiveScan {
    pub size_bytes: Option<f64>,
    pub uncommitted: Option<u32>,
    pub unpushed: Option<u32>,
}

/// Symlinks are not followed, so the thoughts links never count.
pub fn scan_archive(dir: &Path, base_branch: &str, merged_head: Option<&str>) -> ArchiveScan {
    if !dir.is_dir() {
        return ArchiveScan::default();
    }
    let size: u64 = walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum();
    let git = is_live_worktree(dir)
        .then(|| status(dir, base_branch, merged_head, None))
        .filter(|s| s.exists);
    ArchiveScan {
        size_bytes: Some(size as f64),
        uncommitted: git
            .as_ref()
            .filter(|s| s.unreadable.is_none())
            .map(|s| s.dirty + s.untracked),
        unpushed: git.as_ref().map(|s| s.unpushed),
    }
}

pub struct WorktreeManager {
    root: PathBuf,
    env_overlay: Arc<RwLock<BTreeMap<String, String>>>,
    binaries: Option<Arc<BinaryResolver>>,
}

impl WorktreeManager {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            env_overlay: Arc::default(),
            binaries: None,
        }
    }

    /// Shares the runtime's live overlay (ADR-0009 §7) rather than copying
    /// it once, so a later attach's `SSH_AUTH_SOCK` reaches every git shell
    /// this manager spawns from then on.
    pub fn with_env_overlay(mut self, env_overlay: Arc<RwLock<BTreeMap<String, String>>>) -> Self {
        self.env_overlay = env_overlay;
        self
    }

    /// The resolver's `PATH` for every git this manager spawns; without it git
    /// inherits the process's own, which launchd keeps minimal.
    pub fn with_binaries(mut self, binaries: Arc<BinaryResolver>) -> Self {
        self.binaries = Some(binaries);
        self
    }

    async fn child_env(&self) -> Vec<(String, String)> {
        let overlay: Vec<(String, String)> = self
            .env_overlay
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        match &self.binaries {
            Some(binaries) => binaries.child_env(overlay).await,
            None => overlay,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn worktree_dir(&self, mapped_name: &str, slug: &str) -> PathBuf {
        self.root.join(mapped_name).join(slug)
    }

    pub async fn create(&self, git: &Path, spec: &CreateSpec) -> Result<CreatedWorktree> {
        self.create_named(git, spec, None).await
    }

    pub async fn create_named(
        &self,
        git: &Path,
        spec: &CreateSpec,
        slug: Option<&str>,
    ) -> Result<CreatedWorktree> {
        let named = slug.is_some();
        let slug = slug.map_or_else(|| unique_slug(&spec.title), str::to_string);
        let folder = match named {
            true => slug.clone(),
            false => openable_folder(&spec.project_repo, &slug),
        };
        let overlay = self.child_env().await;

        // Best effort: offline still creates, from whatever refs are local.
        if !matches!(spec.mode, CreateMode::Attached { .. })
            && let Err(e) = git_in(
                git,
                &spec.project_repo,
                &["fetch", "--prune", "origin"],
                &overlay,
            )
            .timeout(Duration::from_secs(30))
            .run()
            .await
        {
            tracing::warn!(
                "fetch in {} failed; creating from local refs: {e}",
                spec.project_repo.display()
            );
        }

        match &spec.mode {
            CreateMode::Isolated => {
                let path = self.prepare_worktree_dir(&spec.mapped_name, &folder)?;
                let base = match &spec.base_override {
                    Some(b) => b.clone(),
                    None => detect_base_branch(git, &spec.project_repo, &overlay).await?,
                };
                let stem = format!("{}{slug}", spec.branch_prefix);
                let (branch, reset) = if named {
                    claim_branch(&spec.project_repo, &base, &stem)?
                } else {
                    (stem, false)
                };
                let flag = if reset { "-B" } else { "-b" };
                self.worktree_add(
                    git,
                    &spec.project_repo,
                    &path,
                    &["--no-track", flag, &branch],
                    &base,
                    spec.hooks,
                )
                .await?;
                self.windows_longpaths(git, &path).await;
                Ok(CreatedWorktree {
                    path: path.display().to_string(),
                    branch,
                    slug: folder,
                    base_branch: base,
                })
            }
            CreateMode::Existing { branch } => {
                let path = self.prepare_worktree_dir(&spec.mapped_name, &folder)?;
                let base = detect_base_branch(git, &spec.project_repo, &overlay)
                    .await
                    .unwrap_or_else(|_| branch.clone());
                self.worktree_add(git, &spec.project_repo, &path, &[], branch, spec.hooks)
                    .await?;
                self.windows_longpaths(git, &path).await;
                Ok(CreatedWorktree {
                    path: path.display().to_string(),
                    branch: branch.clone(),
                    slug: folder,
                    base_branch: base,
                })
            }
            CreateMode::Attached { branch, path } => {
                let base = detect_base_branch(git, &spec.project_repo, &overlay)
                    .await
                    .unwrap_or_else(|_| branch.clone());
                Ok(CreatedWorktree {
                    path: path.display().to_string(),
                    branch: branch.clone(),
                    slug,
                    base_branch: base,
                })
            }
            CreateMode::InPlace { branch } => {
                let already_here = crate::gitops::current_branch(&spec.project_repo).as_deref()
                    == Some(branch.as_str());
                if !already_here {
                    let dirty = crate::gitops::checkout_blockers(&spec.project_repo)?;
                    if dirty > 0 {
                        return Err(CoreError::CheckoutDirty { count: dirty });
                    }
                    notes_guard::allow(&spec.project_repo, branch)?;
                    git_in(git, &spec.project_repo, &["checkout", branch], &overlay)
                        .timeout(Duration::from_secs(60))
                        .run()
                        .await?;
                }
                let base = detect_base_branch(git, &spec.project_repo, &overlay)
                    .await
                    .unwrap_or_else(|_| branch.clone());
                Ok(CreatedWorktree {
                    path: spec.project_repo.display().to_string(),
                    branch: branch.clone(),
                    slug,
                    base_branch: base,
                })
            }
        }
    }

    fn prepare_worktree_dir(&self, mapped_name: &str, slug: &str) -> Result<PathBuf> {
        let path = self.worktree_dir(mapped_name, slug);
        if path.exists() {
            return Err(CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("worktree dir already exists: {}", path.display()),
            )));
        }
        std::fs::create_dir_all(path.parent().expect("worktree dir has parent"))?;
        Ok(path)
    }

    async fn worktree_add(
        &self,
        git: &Path,
        project_repo: &Path,
        path: &Path,
        extra: &[&str],
        committish: &str,
        hooks: Hooks,
    ) -> Result<()> {
        let path_str = path.to_str().ok_or_else(|| CoreError::OutputParse {
            program: "worktree add".into(),
            detail: "worktree path is not valid UTF-8".into(),
        })?;
        let overlay = self.child_env().await;
        let (off, no_checkout): (Vec<String>, &[&str]) = match hooks {
            Hooks::Run => (Vec::new(), &[]),
            Hooks::Skip => {
                let declared = config_listing(git, project_repo, r"^hook\.", &overlay).await?;
                (hooks_off(&declared), &["--no-checkout"])
            }
        };
        let args: Vec<&str> = off
            .iter()
            .map(String::as_str)
            .chain(["worktree", "add"])
            .chain(no_checkout.iter().copied())
            .chain(extra.iter().copied())
            .chain([path_str, committish])
            .collect();
        git_in(git, project_repo, &args, &overlay)
            .timeout(Duration::from_secs(120))
            .run()
            .await?;
        if hooks == Hooks::Skip {
            // Listed again here: `includeIf "onbranch:…"` only matches on the new branch.
            let declared = config_listing(git, path, r"^hook\.", &overlay).await?;
            let drivers = config_listing(git, path, r"^filter\.", &overlay).await?;
            let unhooked: Vec<String> = off
                .iter()
                .cloned()
                .chain(hooks_off(&declared))
                .chain(
                    untrusted_filters(&drivers)
                        .into_iter()
                        .flat_map(|setting| ["-c".to_string(), setting]),
                )
                .chain(["-c", "core.fsmonitor=false"].map(str::to_string))
                .chain(["read-tree", "--reset", "-u", "HEAD"].map(str::to_string))
                .collect();
            // Fills the worktree as checkout would, without checkout's post-checkout hook.
            let unhooked: Vec<&str> = unhooked.iter().map(String::as_str).collect();
            git_in(git, path, &unhooked, &overlay)
                .timeout(Duration::from_secs(120))
                .run()
                .await?;
        }
        Ok(())
    }

    async fn windows_longpaths(&self, _git: &Path, _worktree: &Path) {
        #[cfg(windows)]
        {
            let _ = git_in(
                _git,
                _worktree,
                &["config", "core.longpaths", "true"],
                &self.child_env().await,
            )
            .run()
            .await;
        }
    }

    #[expect(clippy::too_many_arguments)]
    pub async fn remove(
        &self,
        git: &Path,
        project_repo: &Path,
        worktree: &Path,
        branch: &str,
        base_branch: &str,
        policy: RemovePolicy,
        delete_branch: bool,
    ) -> Result<()> {
        let overlay = self.child_env().await;
        if is_live_worktree(worktree) {
            if policy == RemovePolicy::Safe {
                ensure_removable(worktree, base_branch, branch)?;
            }
            take_out_links(project_repo, worktree)?;
            let wt = worktree.display().to_string();
            git_in(
                git,
                project_repo,
                &["worktree", "remove", "--force", &wt],
                &overlay,
            )
            .timeout(Duration::from_secs(60))
            .run()
            .await?;
        } else {
            if let Err(e) = git_in(git, project_repo, &["worktree", "prune"], &overlay)
                .run()
                .await
            {
                tracing::warn!("worktree prune in {} failed: {e}", project_repo.display());
            }
            if worktree.exists()
                && let Err(e) = std::fs::remove_dir_all(worktree)
            {
                tracing::warn!("could not remove {}: {e}", worktree.display());
            }
        }

        if delete_branch {
            let delete_flag = if policy == RemovePolicy::ForceDiscard {
                "-D"
            } else {
                "-d"
            };
            // `-d` refuses an unmerged branch by design; the branch stays.
            if let Err(e) = git_in(
                git,
                project_repo,
                &["branch", delete_flag, branch],
                &overlay,
            )
            .run()
            .await
            {
                tracing::info!("kept branch {branch}: {e}");
            }
        }

        Ok(())
    }

    pub async fn prune(&self, git: &Path, project_repo: &Path) -> Result<()> {
        git_in(
            git,
            project_repo,
            &["worktree", "prune"],
            &self.child_env().await,
        )
        .run()
        .await?;
        Ok(())
    }

    pub async fn archive(
        &self,
        git: &Path,
        project_repo: &Path,
        worktree: &Path,
        dest: &Path,
    ) -> Result<bool> {
        let overlay = self.child_env().await;
        if !is_live_worktree(worktree) {
            let _ = git_in(git, project_repo, &["worktree", "prune"], &overlay)
                .run()
                .await;
            let holds_files = std::fs::read_dir(worktree).is_ok_and(|mut d| d.next().is_some());
            if holds_files {
                prepare_archive_destination(dest)?;
                std::fs::rename(worktree, dest)?;
            } else {
                let _ = std::fs::remove_dir(worktree);
            }
            return Ok(false);
        }

        prepare_archive_destination(dest)?;
        move_worktree(git, project_repo, worktree, dest, &overlay).await?;
        Ok(true)
    }

    pub async fn restore(
        &self,
        git: &Path,
        project_repo: &Path,
        archive: &Path,
        target: &Path,
    ) -> Result<()> {
        if target.exists() {
            return Err(CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("restore target already exists: {}", target.display()),
            )));
        }
        if !is_live_worktree(archive) {
            return Err(CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("archived worktree missing: {}", archive.display()),
            )));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }

        move_worktree(git, project_repo, archive, target, &self.child_env().await).await
    }

    pub async fn clean_ignored(&self, git: &Path, worktree: &Path, keep: &[String]) -> Result<()> {
        // WHY: on Windows `git clean` empties the folder behind a junction, so git only lists there.
        let (command, except): (&[&str], &str) = match cfg!(windows) {
            true => (
                &[
                    "ls-files",
                    "-z",
                    "--others",
                    "--ignored",
                    "--directory",
                    "--exclude-standard",
                ],
                "-x",
            ),
            false => (&["clean", "-d", "-f", "-X"], "-e"),
        };
        let notes = cfg!(windows).then_some(notes_guard::OUTER_RULE);
        let keep: Vec<String> = keep
            .iter()
            .map(String::as_str)
            .chain(notes)
            .map(|pat| format!("!{pat}"))
            .collect();
        let args: Vec<&str> = command
            .iter()
            .copied()
            .chain(keep.iter().flat_map(|pat| [except, pat]))
            .collect();
        let root = cfg!(windows).then(|| hold_root(worktree)).transpose()?;
        let ran = git_in(git, worktree, &args, &self.child_env().await)
            .timeout(Duration::from_secs(120))
            .run()
            .await?;
        let Some((root, held)) = root else {
            return Ok(());
        };
        tokio::task::spawn_blocking(move || {
            prune_listed(&root, &ran.stdout);
            drop(held);
        })
        .await
        .map_err(|e| CoreError::Io(std::io::Error::other(e)))
    }

    pub async fn purge_archive(
        &self,
        git: &Path,
        project_repo: &Path,
        archive: &Path,
        branch: &str,
        cleanup: BranchCleanup,
    ) -> Result<()> {
        let overlay = self.child_env().await;
        if archive.exists() {
            std::fs::remove_dir_all(archive)?;
        }
        // Each step after the archive is best effort; the log is the only record of what was left.
        if let Err(e) = git_in(git, project_repo, &["worktree", "prune"], &overlay)
            .run()
            .await
        {
            tracing::warn!("worktree prune in {} failed: {e}", project_repo.display());
        }
        let flag = match cleanup {
            BranchCleanup::Keep => return Ok(()),
            BranchCleanup::SafeLocal => "-d",
            BranchCleanup::Force => "-D",
        };
        if let Err(e) = git_in(git, project_repo, &["branch", flag, branch], &overlay)
            .run()
            .await
        {
            tracing::warn!("purge kept local branch {branch}: {e}");
        }
        if cleanup == BranchCleanup::Force
            && let Err(e) = delete_remote_branch(git, project_repo, branch, &overlay).await
        {
            tracing::warn!("purge kept remote branch {branch}: {e}");
        }
        Ok(())
    }
}

// WHY: `git worktree remove` before Git for Windows 2.54 empties the folder behind a junction.
pub fn take_out_links(project_repo: &Path, worktree: &Path) -> Result<()> {
    if !cfg!(windows) || unfollowed(worktree)?.is_none() {
        return Ok(());
    }
    let (root, _held) = hold_root(worktree)?;
    ensure_git_removes(project_repo, &root)?;
    unlink_inside(&root)
}

fn unlink_inside(dir: &Path) -> Result<()> {
    let (_held, inside) = enter(dir).map_err(|e| about(dir, e))?;
    inside.iter().try_for_each(|path| match unfollowed(path)? {
        Some(meta) if meta.is_symlink() => {
            remove_existing_link(path, &meta).map_err(|e| about(path, e))
        }
        Some(meta) if meta.is_dir() => unlink_inside(path),
        _ => Ok(()),
    })
}

// WHY: git refuses a locked worktree or a folder it doesn't know, and by then the links would be gone.
fn ensure_git_removes(project_repo: &Path, worktree: &Path) -> Result<()> {
    let unreadable = |e: git2::Error| CoreError::OutputParse {
        program: "git2 worktrees".into(),
        detail: e.message().to_string(),
    };
    let refused = |why: String| about(worktree, std::io::Error::other(why).into());
    let own = std::fs::canonicalize(worktree)?;
    let repo = crate::gitops::open_repo(project_repo)?;
    let names = repo.worktrees().map_err(unreadable)?;
    let registered = names
        .iter()
        .flatten()
        .filter_map(|name| repo.find_worktree(name).ok())
        .find(|wt| std::fs::canonicalize(wt.path()).is_ok_and(|path| path == own))
        .ok_or_else(|| refused("git has no worktree registered here".into()))?;
    match registered.is_locked().map_err(unreadable)? {
        git2::WorktreeLockStatus::Unlocked => Ok(()),
        git2::WorktreeLockStatus::Locked(reason) => Err(refused(
            reason
                .map(|reason| reason.trim().to_string())
                .filter(|reason| !reason.is_empty())
                .map_or("the worktree is locked".into(), |reason| {
                    format!("the worktree is locked: {reason}")
                }),
        )),
    }
}

fn prune_listed(root: &Path, listed: &str) {
    let paths: std::collections::BTreeSet<PathBuf> = listed
        .split_terminator('\0')
        .filter(|rel| !rel.contains(char::REPLACEMENT_CHARACTER))
        .map(|rel| Path::new(rel.trim_end_matches('/')))
        .filter(|rel| crate::gitops::is_confined(rel))
        .map(|rel| root.join(rel))
        .collect();
    let paths: Vec<&PathBuf> = paths.iter().collect();
    for (i, path) in paths.iter().enumerate().rev() {
        let listed_inside = paths.get(i + 1).is_some_and(|next| next.starts_with(path));
        if let Err(e) = prune_entry(root, path, listed_inside) {
            tracing::warn!("the prune left some of {}: {e}", path.display());
        }
    }
}

fn prune_entry(root: &Path, path: &Path, listed_inside: bool) -> Result<()> {
    let _parents = hold_parents(root, path)?;
    match unfollowed(path)? {
        Some(meta) if meta.is_symlink() => Ok(()),
        Some(_) if listed_inside => {
            let _ = std::fs::remove_dir(path);
            Ok(())
        }
        _ => prune(path),
    }
}

fn prune(path: &Path) -> Result<()> {
    let Some((held, inside)) = delete_or_enter(path).map_err(|e| about(path, e))? else {
        return Ok(());
    };
    let is_git = |entry: &PathBuf| {
        entry
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
    };
    if inside.iter().any(is_git) {
        let kept = std::io::Error::other("it is a git repository of its own");
        return Err(about(path, kept.into()));
    }
    inside
        .iter()
        .map(|entry| prune(entry))
        .fold(Ok(()), Result::and)?;
    drop(held);
    std::fs::remove_dir(path).map_err(|e| about(path, e.into()))
}

fn delete_or_enter(path: &Path) -> Result<Option<(std::fs::File, Vec<PathBuf>)>> {
    match unfollowed(path)? {
        None => Ok(None),
        Some(meta) if meta.is_symlink() => remove_existing_link(path, &meta).map(|()| None),
        Some(meta) if meta.is_dir() => enter(path).map(Some),
        Some(_) => Ok(std::fs::remove_file(path).map(|()| None)?),
    }
}

fn enter(dir: &Path) -> Result<(std::fs::File, Vec<PathBuf>)> {
    let held = hold(dir)?;
    let inside = std::fs::read_dir(dir)?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_>>()?;
    Ok((held, inside))
}

fn about(path: &Path, e: CoreError) -> CoreError {
    let path = dunce::simplified(path).display();
    CoreError::Io(std::io::Error::other(format!("{path}: {e}")))
}

pub(super) fn unfollowed(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        meta => Ok(Some(meta?)),
    }
}

fn hold_root(dir: &Path) -> Result<(PathBuf, std::fs::File)> {
    // WHY: a `\\?\` path keeps every name exact, such as one ending in a dot, and takes any length.
    let root = dir
        .parent()
        .zip(dir.file_name())
        .map(|(parent, name)| Ok::<_, CoreError>(std::fs::canonicalize(parent)?.join(name)))
        .ok_or_else(|| CoreError::InvalidPath {
            path: dir.display().to_string(),
        })??;
    let held = hold(&root).map_err(|e| about(&root, e))?;
    Ok((root, held))
}

fn hold_parents(root: &Path, path: &Path) -> Result<Vec<std::fs::File>> {
    let parents: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
        .collect();
    parents
        .into_iter()
        .rev()
        .map(|dir| hold(dir).map_err(|e| about(dir, e)))
        .collect()
}

pub(super) fn hold(dir: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // WHY: opens a link itself, and while the handle is open nothing can swap the folder for a link.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    }
    let held = options.open(dir)?;
    match held.metadata()?.is_symlink() {
        true => Err(std::io::Error::other("it is a link").into()),
        false => Ok(held),
    }
}

pub fn prepare_archive_destination(dest: &Path) -> Result<()> {
    if dest.exists() {
        return Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("archive destination already exists: {}", dest.display()),
        )));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// `git worktree move` is a rename, which fails across filesystems (EXDEV), so there the
/// tree is copied, git is repointed at the copy, and only then is the original removed.
async fn move_worktree(
    git: &Path,
    project_repo: &Path,
    from: &Path,
    to: &Path,
    overlay: &[(String, String)],
) -> Result<()> {
    let parent = to.parent().unwrap_or(to);
    if same_filesystem(from, parent)? {
        let (from, to) = (from.display().to_string(), to.display().to_string());
        let mut backoffs = MOVE_RETRY_BACKOFFS.iter();
        loop {
            let moved = git_in(
                git,
                project_repo,
                &["worktree", "move", &from, &to],
                overlay,
            )
            .timeout(Duration::from_secs(120))
            .run()
            .await;
            match (moved, backoffs.next()) {
                // An indexer or virus scanner may hold a file in the tree open for a moment.
                (Err(e), Some(wait))
                    if cfg!(windows) && e.to_string().contains("Permission denied") =>
                {
                    tracing::warn!("worktree move refused, retrying in {wait:?}: {e}");
                    tokio::time::sleep(*wait).await;
                }
                (moved, _) => return moved.map(drop),
            }
        }
    }
    std::fs::create_dir(to).map_err(|e| io_at("create the destination", to, e))?;
    let copied = match copy_worktree(from, to) {
        Ok(()) => {
            let to_arg = to.display().to_string();
            git_in(git, project_repo, &["worktree", "repair", &to_arg], overlay)
                .run()
                .await
                .map(drop)
        }
        Err(e) => Err(io_at("copy the worktree", to, e)),
    };
    if let Err(e) = copied {
        if let Err(cleanup) = std::fs::remove_dir_all(to) {
            tracing::warn!("a partial copy is left at {}: {cleanup}", to.display());
        }
        return Err(e);
    }
    if let Err(e) = std::fs::remove_dir_all(from) {
        tracing::warn!(
            "{} moved to {}, but the original was not fully removed: {e}",
            from.display(),
            to.display()
        );
    }
    Ok(())
}

fn io_at(what: &str, path: &Path, e: std::io::Error) -> CoreError {
    CoreError::Io(std::io::Error::new(
        e.kind(),
        format!("{what} to {}: {e}", path.display()),
    ))
}

#[cfg(unix)]
fn same_filesystem(a: &Path, b: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(a)?.dev() == std::fs::metadata(b)?.dev())
}

#[cfg(not(unix))]
fn same_filesystem(a: &Path, b: &Path) -> Result<bool> {
    let volume = |p: &Path| -> Result<OsString> {
        let full = std::fs::canonicalize(p)?;
        Ok(full
            .components()
            .next()
            .map(|c| c.as_os_str().to_ascii_uppercase())
            .unwrap_or_default())
    };
    Ok(volume(a)? == volume(b)?)
}

fn copy_worktree(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (src, dest) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            copy_symlink(&src, &dest)?;
        } else if kind.is_dir() {
            std::fs::create_dir(&dest)?;
            copy_worktree(&src, &dest)?;
        } else {
            std::fs::copy(&src, &dest)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(src)?, dest)
}

#[cfg(windows)]
fn copy_symlink(src: &Path, dest: &Path) -> std::io::Result<()> {
    let target = std::fs::read_link(src)?;
    if !std::fs::metadata(src).is_ok_and(|m| m.is_dir()) {
        std::os::windows::fs::symlink_file(target, dest)
    } else if target.is_absolute() && super::thoughts_links::on_local_drive(&target) {
        super::thoughts_links::symlink_or_junction(dunce::simplified(&target), dest)
    } else {
        std::os::windows::fs::symlink_dir(target, dest)
    }
}

pub fn is_live_worktree(path: &Path) -> bool {
    path.join(".git").exists()
}

pub fn ensure_removable(worktree: &Path, base_branch: &str, branch: &str) -> Result<()> {
    let status = status(worktree, base_branch, None, None);
    if let Some(detail) = status.unreadable {
        return Err(CoreError::WorktreeUnreadable { detail });
    }
    if status.dirty + status.untracked > 0 {
        return Err(CoreError::WorktreeDirty(status.dirty + status.untracked));
    }
    if status.unpushed > 0 {
        return Err(CoreError::WorktreeUnpushed {
            branch: branch.to_string(),
            count: status.unpushed,
        });
    }
    Ok(())
}

/// `git config --null --get-regexp` as `repo` resolves it; empty when nothing matches.
async fn config_listing(
    git: &Path,
    repo: &Path,
    pattern: &str,
    overlay: &[(String, String)],
) -> Result<String> {
    let args = ["config", "--null", "--get-regexp", pattern];
    let listed = git_in(git, repo, &args, overlay).run_unchecked().await?;
    Ok(listed.stdout)
}

/// `-c` arguments that turn off every hook, from the hooks folder or declared in config, given
/// `git config --null --get-regexp '^hook\.'`. Git still runs `reference-transaction` and
/// `post-index-change` with no checkout, in the new worktree.
fn hooks_off(listing: &str) -> Vec<String> {
    let declared: std::collections::BTreeSet<&str> = listing
        .split_terminator('\0')
        .filter_map(|entry| {
            entry
                .split_once('\n')
                .map_or(Some(entry), |(key, _)| Some(key))
        })
        .filter_map(|key| {
            key.strip_prefix("hook.")?
                .rsplit_once('.')
                .map(|(name, _)| name)
        })
        .collect();
    std::iter::once("core.hooksPath=/dev/null".to_string())
        .chain(
            declared
                .into_iter()
                .map(|name| format!("hook.{name}.enabled=false")),
        )
        .flat_map(|setting| ["-c".to_string(), setting])
        .collect()
}

/// The settings that turn off every smudge filter but stock Git LFS, from `git config --null
/// --get-regexp '^filter\.'`. The worktree's own `.gitattributes` picks which driver a file
/// uses, and a driver such as `./tools/smudge` runs a file from the worktree.
fn untrusted_filters(listing: &str) -> Vec<String> {
    const STOCK_LFS: [&str; 2] = ["git-lfs smudge -- %f", "git-lfs filter-process"];
    let untrusted: std::collections::BTreeSet<&str> = listing
        .split_terminator('\0')
        .filter_map(|entry| entry.split_once('\n'))
        .filter(|(_, value)| !value.is_empty() && !STOCK_LFS.contains(value))
        .filter_map(|(key, _)| {
            let driver = key.strip_prefix("filter.")?;
            driver
                .strip_suffix(".smudge")
                .or_else(|| driver.strip_suffix(".process"))
        })
        .collect();
    untrusted
        .into_iter()
        .flat_map(|driver| {
            [
                format!("filter.{driver}.smudge="),
                format!("filter.{driver}.process="),
                format!("filter.{driver}.required=false"),
            ]
        })
        .collect()
}

pub(crate) fn git_in(git: &Path, repo: &Path, args: &[&str], overlay: &[(String, String)]) -> Exec {
    let repo_arg: OsString = repo.as_os_str().to_os_string();
    let exec = Exec::new(git)
        .arg("-C")
        .arg(repo_arg)
        .args(args.iter().copied())
        .envs(overlay.iter().cloned());
    // WHY: a local write a stop cut off leaves a half checkout behind, so it keeps its timeout; only a
    // git that may wait on a remote is ended at the stop's window. A read neither writes nor waits.
    match subcommand(args) {
        Some("fetch" | "push" | "ls-remote" | "clone") => exec.in_repo(repo),
        Some("diff" | "rev-parse" | "symbolic-ref" | "status" | "log" | "show" | "ls-files") => {
            exec
        }
        Some("config") if args.iter().any(|arg| arg.starts_with("--get")) => exec,
        _ => exec.finishes_on_stop().in_repo(repo),
    }
}

fn subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "-c" | "-C" => {
                args.next();
            }
            option if option.starts_with('-') => {}
            subcommand => return Some(subcommand),
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PullOutcome {
    UpToDate,
    Merged,
    Conflicts { files: Vec<String> },
}

pub async fn pull_base(
    git: &Path,
    worktree: &Path,
    base: &str,
    overlay: &[(String, String)],
) -> Result<PullOutcome> {
    let branch = base.trim_prefix("origin/");

    if let Err(e) = git_in(git, worktree, &["fetch", "origin", branch], overlay)
        .timeout(Duration::from_secs(60))
        .run()
        .await
    {
        tracing::warn!("fetching {branch} failed; merging the local origin/{branch}: {e}");
    }

    let merge_ref = crate::gitops::open_repo(worktree)
        .map_or_else(|_| base.to_string(), |repo| update_ref(&repo, base));
    notes_guard::allow(worktree, &merge_ref)?;

    let out = git_in(
        git,
        worktree,
        &["merge", "--no-edit", "--no-stat", &merge_ref],
        overlay,
    )
    .timeout(Duration::from_secs(120))
    .run_unchecked()
    .await?;

    if out.exit_code == Some(0) {
        return Ok(if out.stdout.contains("Already up to date") {
            PullOutcome::UpToDate
        } else {
            PullOutcome::Merged
        });
    }

    let files = unmerged_files(git, worktree, overlay).await;
    if !files.is_empty() {
        return Ok(PullOutcome::Conflicts { files });
    }
    Err(CoreError::Exec {
        program: "git merge".into(),
        exit: out.exit_code,
        stderr_tail: out.stderr.trim().to_string(),
    })
}

pub async fn pull_upstream(
    git: &Path,
    worktree: &Path,
    base: &str,
    overlay: &[(String, String)],
) -> Result<PullOutcome> {
    let (refname, remote, branch) = crate::gitops::current_branch(worktree)
        .and_then(|branch| {
            let repo = crate::gitops::open_repo(worktree).ok()?;
            let refname = crate::gitops::pushed_ref(&repo, &branch, base)?
                .name()?
                .to_string();
            let (remote, branch) = crate::gitops::remote_ref_parts(&repo, &refname)?;
            Some((refname, remote, branch))
        })
        .ok_or_else(|| CoreError::Exec {
            program: "git pull".into(),
            exit: None,
            stderr_tail: "this branch has not been pushed".into(),
        })?;

    if let Err(e) = git_in(git, worktree, &["fetch", &remote, &branch], overlay)
        .timeout(Duration::from_secs(60))
        .run()
        .await
    {
        tracing::warn!("fetching {remote}/{branch} failed; merging the local {refname}: {e}");
    }
    notes_guard::allow(worktree, &refname)?;

    let out = git_in(
        git,
        worktree,
        &["merge", "--ff-only", "--no-stat", &refname],
        overlay,
    )
    .timeout(Duration::from_secs(120))
    .run_unchecked()
    .await?;
    if out.exit_code != Some(0) {
        return Err(CoreError::Exec {
            program: "git merge --ff-only".into(),
            exit: out.exit_code,
            stderr_tail: out.stderr.trim().to_string(),
        });
    }
    Ok(if out.stdout.contains("Already up to date") {
        PullOutcome::UpToDate
    } else {
        PullOutcome::Merged
    })
}

pub async fn fetch_remote(
    git: &Path,
    worktree: &Path,
    base: Option<&str>,
    overlay: &[(String, String)],
) -> Result<()> {
    let Some(remote) = crate::gitops::fetch_remote_for(worktree, base) else {
        return Ok(());
    };
    git_in(git, worktree, &["fetch", "--prune", &remote], overlay)
        .timeout(Duration::from_secs(60))
        .run()
        .await?;
    Ok(())
}

pub async fn fetch_unattended(
    git: &Path,
    repo: &Path,
    remotes: &[String],
    overlay: &[(String, String)],
) -> Result<()> {
    let mut args = vec![
        "-c",
        "core.askPass=",
        "-c",
        "credential.interactive=never",
        "fetch",
        "--prune",
        "--no-write-fetch-head",
        "--multiple",
    ];
    args.extend(remotes.iter().map(String::as_str));
    git_in(git, repo, &args, &unattended(overlay))
        .timeout(Duration::from_secs(60))
        .run()
        .await?;
    Ok(())
}

pub async fn fetch_pr_head_unattended(
    git: &Path,
    worktree: &Path,
    base: Option<&str>,
    pr_number: u32,
    head_oid: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    let Some(remote) = crate::gitops::fetch_remote_for(worktree, base) else {
        return Ok(());
    };
    let env = unattended(overlay);
    let pr_ref = format!("refs/pull/{pr_number}/head");
    let first = git_in(
        git,
        worktree,
        &[
            "-c",
            "core.askPass=",
            "-c",
            "credential.interactive=never",
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            &remote,
            &pr_ref,
        ],
        &env,
    )
    .timeout(Duration::from_secs(30))
    .run()
    .await;
    if first.is_ok() {
        return Ok(());
    }
    git_in(
        git,
        worktree,
        &[
            "-c",
            "core.askPass=",
            "-c",
            "credential.interactive=never",
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            &remote,
            head_oid,
        ],
        &env,
    )
    .timeout(Duration::from_secs(30))
    .run()
    .await?;
    Ok(())
}

pub async fn ls_remote_unattended(
    git: &Path,
    repo: &Path,
    remote: &str,
    branch: &str,
    overlay: &[(String, String)],
) -> Result<Option<String>> {
    let pattern = format!("refs/heads/{branch}");
    let args = [
        "-c",
        "core.askPass=",
        "-c",
        "credential.interactive=never",
        "ls-remote",
        remote,
        &pattern,
    ];
    let out = git_in(git, repo, &args, &unattended(overlay))
        .timeout(Duration::from_secs(20))
        .run()
        .await?;
    Ok(out
        .stdout
        .lines()
        .find_map(|line| line.split_once('\t').filter(|(_, name)| *name == pattern))
        .map(|(oid, _)| oid.to_string()))
}

pub(crate) fn unattended(overlay: &[(String, String)]) -> Vec<(String, String)> {
    let no_prompts = [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ASKPASS", ""),
        ("SSH_ASKPASS", ""),
        ("SSH_ASKPASS_REQUIRE", "never"),
        ("GCM_INTERACTIVE", "never"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()));
    overlay.iter().cloned().chain(no_prompts).collect()
}

pub async fn create_tracking_branch(
    git: &Path,
    repo: &Path,
    local: &str,
    remote_ref: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    git_in(
        git,
        repo,
        &["branch", "--track", local, remote_ref],
        overlay,
    )
    .timeout(Duration::from_secs(60))
    .run()
    .await?;
    Ok(())
}

pub async fn delete_remote_branch(
    git: &Path,
    repo: &Path,
    branch: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    git_in(git, repo, &["push", "origin", "--delete", branch], overlay)
        .timeout(Duration::from_secs(60))
        .run()
        .await?;
    Ok(())
}

/// Run inside the worktree, so git moves that worktree's HEAD along with the branch.
pub async fn rename_branch(
    git: &Path,
    worktree: &Path,
    from: &str,
    to: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    git_in(git, worktree, &["branch", "-m", from, to], overlay)
        .run()
        .await?;
    Ok(())
}

async fn unmerged_files(git: &Path, worktree: &Path, overlay: &[(String, String)]) -> Vec<String> {
    match git_in(
        git,
        worktree,
        &["diff", "--name-only", "--diff-filter=U"],
        overlay,
    )
    .run()
    .await
    {
        Ok(out) => out
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
        Err(_) => Vec::new(),
    }
}

pub async fn detect_base_branch(
    git: &Path,
    repo: &Path,
    overlay: &[(String, String)],
) -> Result<String> {
    if let Ok(out) = git_in(
        git,
        repo,
        &["symbolic-ref", "refs/remotes/origin/HEAD"],
        overlay,
    )
    .run()
    .await
    {
        let full = out.stdout.trim();
        if let Some(short) = full.strip_prefix("refs/remotes/")
            && !short.is_empty()
        {
            return Ok(short.to_string());
        }
    }
    for candidate in ["origin/main", "origin/master", "main", "master"] {
        let probe = git_in(
            git,
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{candidate}^{{commit}}"),
            ],
            overlay,
        )
        .run_unchecked()
        .await?;
        if probe.exit_code == Some(0) {
            return Ok(candidate.to_string());
        }
    }
    Err(CoreError::OutputParse {
        program: "base detection".into(),
        detail: format!(
            "no main/master branch found in {}, pass a base branch explicitly",
            repo.display()
        ),
    })
}

pub fn folder_status(dir: &Path) -> WorktreeStatus {
    WorktreeStatus {
        exists: dir.is_dir(),
        branch: None,
        dirty: 0,
        additions: 0,
        deletions: 0,
        untracked: 0,
        base: Divergence::default(),
        upstream: None,
        unpushed: 0,
        thoughts: LinkStatus::Unsupported,
        unreadable: None,
    }
}

fn update_ref(repo: &git2::Repository, base: &str) -> String {
    let remote = format!("origin/{}", base.trim_prefix("origin/"));
    if repo
        .find_reference(&format!("refs/remotes/{remote}"))
        .is_ok()
    {
        remote
    } else {
        base.to_string()
    }
}

fn commit_of(repo: &git2::Repository, rev: &str) -> Option<git2::Oid> {
    let commit = repo.revparse_single(rev).ok()?.peel_to_commit().ok()?;
    Some(commit.id())
}

// Hiding 5,000 remote tips costs ~20 ms per walk, and status() runs on every watcher event; the
// count is a pure function of these oids, so repeat reads skip the walk.
static LOCAL_ONLY: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

fn local_only(
    repo: &git2::Repository,
    head: git2::Oid,
    base_tip: Option<git2::Oid>,
    merged: Option<git2::Oid>,
) -> Option<u32> {
    let mut tips: Vec<git2::Oid> = repo
        .references_glob("refs/remotes/*")
        .ok()?
        .flatten()
        .filter_map(|r| r.target())
        .collect();
    tips.sort_unstable();
    tips.dedup();
    // With no remote-tracking ref, `--not --remotes` hides nothing: count past the base.
    let floor = if tips.is_empty() { base_tip } else { None };
    let hidden: Vec<git2::Oid> = tips.into_iter().chain(floor).chain(merged).collect();
    let key = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (head, &hidden).hash(&mut hasher);
        hasher.finish()
    };
    if let Some(&count) = LOCAL_ONLY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
    {
        return Some(count);
    }
    let mut walk = repo.revwalk().ok()?;
    walk.push(head).ok()?;
    for oid in &hidden {
        let _ = walk.hide(*oid);
    }
    let count = walk.count() as u32;
    let mut memo = LOCAL_ONLY.lock().unwrap_or_else(PoisonError::into_inner);
    if memo.len() >= 4096 {
        memo.clear();
    }
    memo.insert(key, count);
    Some(count)
}

/// `merged_head` is the head of the branch's merged PR: a squash merge delivered the commits it
/// reaches under other ids, so they are not unpushed.
pub fn status(
    worktree: &Path,
    base_branch: &str,
    merged_head: Option<&str>,
    thoughts: Option<LinkStatus>,
) -> WorktreeStatus {
    let missing = WorktreeStatus {
        exists: false,
        branch: None,
        dirty: 0,
        additions: 0,
        deletions: 0,
        untracked: 0,
        base: Divergence::default(),
        upstream: None,
        unpushed: 0,
        thoughts: thoughts.unwrap_or(LinkStatus::Broken),
        unreadable: None,
    };
    if !worktree.exists() {
        return missing;
    }
    let Ok(repo) = crate::gitops::open_repo(worktree) else {
        return missing;
    };

    let (changes, unreadable) =
        match crate::gitops::read_changes(&repo, git2::StatusShow::IndexAndWorkdir) {
            Ok(changes) => (changes, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
    let (mut dirty, mut untracked) = (0u32, 0u32);
    for change in &changes {
        if change.status.intersects(git2::Status::WT_NEW) {
            untracked += 1;
        }
        if change.tracked() {
            dirty += 1;
        }
    }

    let (additions, deletions) = crate::gitops::worktree_diff_line_counts(&repo, &changes);

    let head = repo.head().ok();
    let branch = head
        .as_ref()
        .filter(|h| h.is_branch())
        .and_then(|h| h.shorthand())
        .map(String::from);

    let local = head.as_ref().and_then(|h| h.target());
    let divergence = |target: git2::Oid| -> Option<Divergence> {
        let (ahead, behind) = repo.graph_ahead_behind(local?, target).ok()?;
        Some(Divergence {
            ahead: ahead as u32,
            behind: behind as u32,
        })
    };
    let base_ref = update_ref(&repo, base_branch);
    let base_tip = commit_of(&repo, &base_ref);
    let base = base_tip.and_then(divergence).unwrap_or_default();
    let upstream = branch
        .as_deref()
        .and_then(|b| crate::gitops::pushed_ref(&repo, b, base_branch))
        .and_then(|r| {
            let d = divergence(r.target()?)?;
            Some(Upstream {
                name: r.shorthand()?.to_string(),
                ahead: d.ahead,
                behind: d.behind,
            })
        });
    let base_is_remote = repo
        .find_reference(&format!("refs/remotes/{base_ref}"))
        .is_ok();
    let all_pushed = upstream.as_ref().is_some_and(|u| u.ahead == 0)
        || (base_is_remote && base_tip.is_some() && base.ahead == 0);
    let unpushed = match local {
        Some(head) if !all_pushed => {
            let merged = merged_head
                .and_then(|h| git2::Oid::from_str(h).ok())
                .filter(|oid| repo.odb().is_ok_and(|odb| odb.exists(*oid)));
            local_only(&repo, head, base_tip, merged).unwrap_or(base.ahead)
        }
        _ => 0,
    };

    WorktreeStatus {
        exists: true,
        branch,
        dirty,
        additions,
        deletions,
        untracked,
        base,
        upstream,
        unpushed,
        thoughts: thoughts.unwrap_or(LinkStatus::Ok),
        unreadable,
    }
}

/// `stem`, or the first free `stem-N`. An existing branch no worktree holds and that `base`
/// already contains is reused (`true`): resetting it to `base` loses no commit.
fn claim_branch(repo_path: &Path, base: &str, stem: &str) -> Result<(String, bool)> {
    let held: std::collections::HashSet<String> = crate::gitops::branch_worktrees(repo_path)?
        .into_iter()
        .map(|(branch, _)| branch)
        .chain(crate::gitops::current_branch(repo_path))
        .collect();
    let git_err = |e: git2::Error| CoreError::OutputParse {
        program: "git2 claim branch".into(),
        detail: e.message().to_string(),
    };
    let repo = crate::gitops::open_repo(repo_path)?;
    let base = repo
        .revparse_single(base)
        .and_then(|o| o.peel_to_commit())
        .map_err(git_err)?
        .id();
    for n in 1u32.. {
        let name = match n {
            1 => stem.to_string(),
            n => format!("{stem}-{n}"),
        };
        let Ok(existing) = repo.find_branch(&name, git2::BranchType::Local) else {
            return Ok((name, false));
        };
        let tip = existing.get().peel_to_commit().map_err(git_err)?.id();
        let merged = tip == base || repo.graph_descendant_of(base, tip).map_err(git_err)?;
        if merged && !held.contains(&name) {
            return Ok((name, true));
        }
    }
    unreachable!("some stem-N is free")
}

pub fn unique_slug(title: &str) -> String {
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..4];
    format!("{}-{suffix}", slug_stem(title))
}

// WHY: libgit2 on Windows caps a git dir at MAX_PATH less its longest pack name (68), whatever
// `core.longpaths` says.
fn openable_folder(project_repo: &Path, slug: &str) -> String {
    const MAX_GIT_DIR: usize = 260 - 68;
    let common = cfg!(windows)
        .then(|| crate::gitops::open_repo(project_repo).ok())
        .flatten()
        .map(|repo| crate::gitops::common_dir(&repo));
    let Some((common, (stem, suffix))) = common.zip(slug.rsplit_once('-')) else {
        return slug.to_string();
    };
    let common = dunce::canonicalize(&common).unwrap_or(common);
    let around = common.join("worktrees").join("-").display().to_string();
    let taken = around.chars().count() + suffix.len() + 1;
    let room = MAX_GIT_DIR.saturating_sub(taken).max(1);
    let kept = stem[..stem.len().min(room)].trim_end_matches('-');
    format!("{kept}-{suffix}")
}

pub fn slug_stem(title: &str) -> String {
    let mut kebab = String::new();
    let mut last_dash = true;
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            kebab.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            kebab.push('-');
            last_dash = true;
        }
        if kebab.len() >= 48 {
            break;
        }
    }
    let kebab = kebab.trim_matches('-');
    if kebab.is_empty() { "work-item" } else { kebab }.to_string()
}
