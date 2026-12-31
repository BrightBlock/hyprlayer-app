use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

pub(crate) const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThoughtsRepoStatus {
    pub branch: Option<String>,
    pub dirty: u32,
    pub ahead: u32,
    pub behind: u32,
    pub has_remote: bool,
}

pub(crate) fn open_repo(path: &Path) -> Result<git2::Repository> {
    git2::Repository::open(path).map_err(|e| CoreError::OutputParse {
        program: "git2 open".into(),
        detail: format!("{}: {}", path.display(), e.message()),
    })
}

pub fn git_dir(worktree: &Path) -> Option<PathBuf> {
    Some(open_repo(worktree).ok()?.path().to_path_buf())
}

/// A linked worktree's git dir names the shared one in its `commondir` file; git2 0.19 has no accessor.
pub(crate) fn common_dir(repo: &git2::Repository) -> PathBuf {
    let git_dir = repo.path();
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(shared) => git_dir.join(shared.trim()),
        Err(_) => git_dir.to_path_buf(),
    }
}

mod renames;

pub(crate) fn status_options() -> git2::StatusOptions {
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .exclude_submodules(false);
    opts
}

const WT_ANY: git2::Status = git2::Status::WT_NEW
    .union(git2::Status::WT_MODIFIED)
    .union(git2::Status::WT_DELETED)
    .union(git2::Status::WT_TYPECHANGE)
    .union(git2::Status::WT_RENAMED);

pub(crate) struct Change {
    pub(crate) path: String,
    pub(crate) status: git2::Status,
    pub(crate) renamed_from: Option<String>,
    pub(crate) copied_from: Option<String>,
    pub(crate) gitlink: bool,
    head: Option<Side>,
    staged: Option<Side>,
}

type Side = (git2::Oid, u32);

impl Change {
    fn unstaged(&self) -> bool {
        self.status.intersects(WT_ANY)
    }

    fn old_path(&self) -> Option<&str> {
        self.renamed_from.as_deref().or(self.copied_from.as_deref())
    }

    pub(crate) fn tracked(&self) -> bool {
        !(self.status - git2::Status::WT_NEW).is_empty()
    }
}

fn is_app_internal(path: &str) -> bool {
    use crate::repo_settings::{HYPRLAYER_DIR, SETTINGS_FILE};
    is_hyprlayer_internal(path)
        && path
            .strip_prefix(HYPRLAYER_DIR)
            .and_then(|p| p.strip_prefix('/'))
            != Some(SETTINGS_FILE)
}

fn checked_out_head(worktree: &Path, rel: &str) -> Option<git2::Oid> {
    git2::Repository::open(worktree.join(rel))
        .ok()?
        .head()
        .ok()?
        .target()
}

fn submodule_head_moved(worktree: Option<&Path>, rel: &str, recorded: Option<git2::Oid>) -> bool {
    worktree
        .and_then(|w| checked_out_head(w, rel))
        .is_some_and(|head| Some(head) != recorded)
}

fn only_dirty_content(delta: &git2::DiffDelta<'_>) -> bool {
    let gitlink = delta.new_file().mode() == git2::FileMode::Commit
        || delta.old_file().mode() == git2::FileMode::Commit;
    gitlink
        && delta.status() == git2::Delta::Modified
        && delta.old_file().id() == delta.new_file().id()
}

fn is_skip_worktree(index: Option<&git2::Index>, rel: &str) -> bool {
    index
        .and_then(|i| i.get_path(Path::new(rel), 0))
        .is_some_and(|e| {
            git2::IndexEntryExtendedFlag::from_bits_truncate(e.flags_extended).is_skip_worktree()
        })
}

pub(crate) fn read_changes(repo: &git2::Repository, show: git2::StatusShow) -> Result<Vec<Change>> {
    let mut opts = status_options();
    opts.show(show);
    let statuses = repo
        .statuses(Some(&mut opts))
        .map_err(|e| git_err("git2 status", e))?;
    let index = repo.index().ok();
    let worktree = repo.workdir().map(Path::to_path_buf);
    let side = |f: git2::DiffFile<'_>| (f.id(), u32::from(f.mode()));

    let mut changes = Vec::new();
    for entry in statuses.iter() {
        let Some(path) = entry.path() else {
            continue;
        };
        if crate::worktree::is_thoughts_path(path) {
            continue;
        }
        let mut status = entry.status();
        let to_index = entry.head_to_index();
        let to_workdir = entry.index_to_workdir();
        let head_side = to_index
            .as_ref()
            .filter(|_| !status.contains(git2::Status::INDEX_NEW))
            .map(|d| side(d.old_file()));
        let index_side = match &to_index {
            Some(d) if !status.contains(git2::Status::INDEX_DELETED) => Some(side(d.new_file())),
            _ => to_workdir
                .as_ref()
                .filter(|_| !status.contains(git2::Status::WT_NEW))
                .map(|d| side(d.old_file())),
        };
        let gitlink = [head_side, index_side]
            .iter()
            .flatten()
            .any(|&(_, mode)| mode == u32::from(git2::FileMode::Commit));
        if is_app_internal(path) {
            status.remove(git2::Status::WT_NEW);
        }
        if status.contains(git2::Status::WT_DELETED) && is_skip_worktree(index.as_ref(), path) {
            status.remove(git2::Status::WT_DELETED);
        }
        if gitlink
            && status.contains(git2::Status::WT_MODIFIED)
            && !submodule_head_moved(worktree.as_deref(), path, index_side.map(|(oid, _)| oid))
        {
            status.remove(git2::Status::WT_MODIFIED);
        }
        if !status.is_empty() {
            let intent_to_add = status.contains(git2::Status::INDEX_NEW)
                && index
                    .as_ref()
                    .and_then(|i| i.get_path(Path::new(path), 0))
                    .is_some_and(|e| {
                        git2::IndexEntryExtendedFlag::from_bits_truncate(e.flags_extended)
                            .is_intent_to_add()
                    });
            changes.push(Change {
                path: path.to_string(),
                status,
                renamed_from: None,
                copied_from: None,
                gitlink,
                head: head_side.filter(|(oid, _)| !oid.is_zero()),
                staged: index_side.filter(|_| !intent_to_add),
            });
        }
    }
    pair_renames(repo, &mut changes);
    Ok(changes)
}

fn pair_renames(repo: &git2::Repository, changes: &mut Vec<Change>) {
    let Some(detect) = renames::rename_detection(repo) else {
        return;
    };
    let mut source_flags = git2::Status::INDEX_DELETED;
    if detect.copies {
        source_flags |= git2::Status::INDEX_MODIFIED | git2::Status::INDEX_TYPECHANGE;
    }
    let collect =
        |flags: git2::Status, side: fn(&Change) -> Option<Side>| -> Vec<(usize, git2::Oid, u32)> {
            changes
                .iter()
                .enumerate()
                .filter(|(_, c)| c.status.intersects(flags))
                .filter_map(|(i, c)| side(c).map(|(oid, mode)| (i, oid, mode)))
                .collect()
        };
    let sources = collect(source_flags, |c| c.head);
    let targets = collect(git2::Status::INDEX_NEW, |c| c.staged);
    if sources.is_empty() || targets.is_empty() {
        return;
    }
    let sides = |list: &[(usize, git2::Oid, u32)]| -> Vec<renames::Side<'_>> {
        list.iter()
            .map(|&(i, oid, mode)| renames::Side {
                path: &changes[i].path,
                oid,
                mode,
                stays: !changes[i].status.contains(git2::Status::INDEX_DELETED),
            })
            .collect()
    };
    let pairs = renames::pair(repo, &sides(&sources), &sides(&targets), &detect);
    for pair in pairs {
        let (source, target) = (sources[pair.src].0, targets[pair.dst].0);
        let from = changes[source].path.clone();
        changes[target].head = changes[source].head;
        if pair.copy {
            changes[target].copied_from = Some(from);
            continue;
        }
        changes[source].status.remove(git2::Status::INDEX_DELETED);
        let target = &mut changes[target];
        target.status.remove(git2::Status::INDEX_NEW);
        target.status.insert(git2::Status::INDEX_RENAMED);
        target.renamed_from = Some(from);
    }
    changes.retain(|c| !c.status.is_empty());
}

fn delta_path(delta: &git2::DiffDelta<'_>) -> String {
    delta
        .new_file()
        .path()
        .or_else(|| delta.old_file().path())
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn hides_delta(index: Option<&git2::Index>, delta: &git2::DiffDelta<'_>) -> bool {
    let path = delta_path(delta);
    crate::worktree::is_thoughts_path(&path)
        || (is_app_internal(&path) && delta.status() == git2::Delta::Untracked)
        || (delta.status() == git2::Delta::Deleted && is_skip_worktree(index, &path))
        || only_dirty_content(delta)
}

pub(crate) fn upstream_oid(repo: &git2::Repository, head: &git2::Reference) -> Option<git2::Oid> {
    head.shorthand()
        .and_then(|name| repo.find_branch(name, git2::BranchType::Local).ok())
        .and_then(|b| b.upstream().ok())
        .and_then(|u| u.get().target())
}

pub(crate) fn remote_ref_parts(repo: &git2::Repository, refname: &str) -> Option<(String, String)> {
    let remote = repo.branch_remote_name(refname).ok()?;
    let remote = remote.as_str()?;
    let branch = refname.strip_prefix(&format!("refs/remotes/{remote}/"))?;
    Some((remote.to_string(), branch.to_string()))
}

fn is_base_ref(repo: &git2::Repository, upstream: &git2::Reference, base: &str) -> bool {
    let base_branch = remote_ref_parts(repo, &format!("refs/remotes/{base}"))
        .map_or_else(|| base.to_string(), |(_, branch)| branch);
    upstream
        .name()
        .and_then(|name| remote_ref_parts(repo, name))
        .is_some_and(|(_, branch)| branch == base_branch)
}

pub(crate) fn pushed_ref<'r>(
    repo: &'r git2::Repository,
    branch: &str,
    base: &str,
) -> Option<git2::Reference<'r>> {
    repo.find_branch(branch, git2::BranchType::Local)
        .ok()
        .and_then(|b| b.upstream().ok())
        .map(git2::Branch::into_reference)
        .filter(|r| r.is_remote() && !is_base_ref(repo, r, base))
        .or_else(|| {
            repo.find_reference(&format!("refs/remotes/origin/{branch}"))
                .ok()
        })
}

pub(crate) fn untrack_base(dir: &Path, branch: &str, base: &str) -> Result<bool> {
    let repo = open_repo(dir)?;
    let Ok(mut local) = repo.find_branch(branch, git2::BranchType::Local) else {
        return Ok(false);
    };
    let tracks_base = local
        .upstream()
        .is_ok_and(|u| is_base_ref(&repo, u.get(), base));
    if tracks_base {
        local
            .set_upstream(None)
            .map_err(|e| git_err("git2 branch --unset-upstream", e))?;
    }
    Ok(tracks_base)
}

pub(crate) fn fetch_remote_for(dir: &Path, base: Option<&str>) -> Option<String> {
    let repo = open_repo(dir).ok()?;
    let configured = |base: &str| {
        remote_ref_parts(&repo, &format!("refs/remotes/{base}"))
            .map(|(remote, _)| remote)
            .or_else(|| {
                let remote = repo
                    .branch_upstream_remote(&format!("refs/heads/{base}"))
                    .ok()?;
                remote.as_str().filter(|r| *r != ".").map(String::from)
            })
    };
    base.and_then(configured).or_else(|| {
        repo.find_remote("origin")
            .ok()
            .map(|_| "origin".to_string())
    })
}

fn branch_tip(repo: &git2::Repository, branch: &str) -> Option<git2::Oid> {
    repo.find_branch(branch, git2::BranchType::Local)
        .ok()
        .and_then(|b| b.get().target())
        .or_else(|| repo.head().ok()?.target())
}

fn has_object(repo: &git2::Repository, oid: git2::Oid) -> bool {
    repo.odb().is_ok_and(|odb| odb.exists(oid))
}

pub(crate) fn pr_head_is_ours(
    dir: &Path,
    branch: &str,
    base: &str,
    head_oid: &str,
) -> Option<bool> {
    let repo = open_repo(dir).ok()?;
    let oid = git2::Oid::from_str(head_oid).ok()?;
    let contains =
        |tip: git2::Oid| tip == oid || repo.graph_descendant_of(tip, oid).unwrap_or(false);
    let pushed = pushed_ref(&repo, branch, base).and_then(|r| r.target());
    Some(branch_tip(&repo, branch).is_some_and(contains) || pushed.is_some_and(contains))
}

pub(crate) fn has_local_branch(dir: &Path, branch: &str) -> bool {
    open_repo(dir).is_ok_and(|repo| repo.find_branch(branch, git2::BranchType::Local).is_ok())
}

pub(crate) fn local_tip(dir: &Path, branch: &str) -> Option<String> {
    branch_tip(&open_repo(dir).ok()?, branch).map(|o| o.to_string())
}

pub(crate) fn remote_tip(dir: &Path, remote: &str, branch: &str) -> Option<String> {
    let repo = open_repo(dir).ok()?;
    let oid = repo
        .refname_to_id(&format!("refs/remotes/{remote}/{branch}"))
        .ok()?;
    Some(oid.to_string())
}

/// Every local and pushed commit of `branch` is in the merged head `head_oid`.
pub(crate) fn fully_merged(dir: &Path, branch: &str, head_oid: &str) -> bool {
    let Ok(repo) = open_repo(dir) else {
        return false;
    };
    let Some(head) = git2::Oid::from_str(head_oid)
        .ok()
        .filter(|h| has_object(&repo, *h))
    else {
        return false;
    };
    let pushed = repo
        .refname_to_id(&format!("refs/remotes/origin/{branch}"))
        .ok();
    [branch_tip(&repo, branch), pushed]
        .into_iter()
        .flatten()
        .all(|tip| tip == head || repo.graph_descendant_of(head, tip).unwrap_or(false))
}

pub(crate) fn has_work_past(
    dir: &Path,
    branch: &str,
    head_oid: &str,
    tip_then: Option<&str>,
) -> bool {
    let Ok(repo) = open_repo(dir) else {
        return false;
    };
    let Some(tip) = branch_tip(&repo, branch) else {
        return false;
    };
    match git2::Oid::from_str(head_oid)
        .ok()
        .filter(|h| has_object(&repo, *h))
    {
        Some(head) => tip != head && !repo.graph_descendant_of(head, tip).unwrap_or(false),
        None => tip_then.is_some_and(|then| then != tip.to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckoutSafety {
    Safe,
    MissingPrHead,
    Unsafe,
}

pub(crate) fn check_checkout_merged(
    dir: &Path,
    expected_branch: Option<&str>,
    head_oid: &str,
) -> CheckoutSafety {
    let Ok(repo) = open_repo(dir) else {
        return CheckoutSafety::Unsafe;
    };
    if repo.state() != git2::RepositoryState::Clean {
        return CheckoutSafety::Unsafe;
    }
    let Ok(changes) = read_changes(&repo, git2::StatusShow::IndexAndWorkdir) else {
        return CheckoutSafety::Unsafe;
    };
    if !changes.is_empty() {
        return CheckoutSafety::Unsafe;
    }
    let Ok(head_ref) = repo.head() else {
        return CheckoutSafety::Unsafe;
    };
    if !head_ref.is_branch() {
        return CheckoutSafety::Unsafe;
    }
    if let Some(expected) = expected_branch
        && head_ref.shorthand() != Some(expected)
    {
        return CheckoutSafety::Unsafe;
    }
    let Some(local_head) = head_ref.target() else {
        return CheckoutSafety::Unsafe;
    };
    let Ok(pr_head) = git2::Oid::from_str(head_oid) else {
        return CheckoutSafety::Unsafe;
    };
    if !has_object(&repo, pr_head) {
        return CheckoutSafety::MissingPrHead;
    }
    if local_head == pr_head
        || repo
            .graph_descendant_of(pr_head, local_head)
            .unwrap_or(false)
    {
        CheckoutSafety::Safe
    } else {
        CheckoutSafety::Unsafe
    }
}

pub fn list_branches(repo_path: &Path) -> Result<Vec<String>> {
    let repo = open_repo(repo_path)?;
    let branches = repo.branches(None).map_err(|e| CoreError::OutputParse {
        program: "git2 branches".into(),
        detail: e.message().to_string(),
    })?;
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
    names.sort();
    names.dedup();
    Ok(names)
}

pub fn list_local_branches(repo_path: &Path) -> Result<Vec<String>> {
    let repo = open_repo(repo_path)?;
    let branches =
        repo.branches(Some(git2::BranchType::Local))
            .map_err(|e| CoreError::OutputParse {
                program: "git2 local branches".into(),
                detail: e.message().to_string(),
            })?;
    let mut names = Vec::new();
    for (branch, _kind) in branches.flatten() {
        if let Ok(Some(name)) = branch.name() {
            names.push(name.to_string());
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

pub fn list_remote_branches(repo_path: &Path) -> Result<Vec<String>> {
    let repo = open_repo(repo_path)?;
    let branches =
        repo.branches(Some(git2::BranchType::Remote))
            .map_err(|e| CoreError::OutputParse {
                program: "git2 remote branches".into(),
                detail: e.message().to_string(),
            })?;
    let mut names = Vec::new();
    for (branch, _kind) in branches.flatten() {
        if let Ok(Some(name)) = branch.name() {
            if name.ends_with("/HEAD") {
                continue;
            }
            names.push(name.to_string());
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

pub fn local_name_for_remote(remote_ref: &str) -> Option<&str> {
    remote_ref
        .split_once('/')
        .map(|(_remote, rest)| rest)
        .filter(|rest| !rest.is_empty())
}

pub fn current_branch(repo_path: &Path) -> Option<String> {
    let repo = open_repo(repo_path).ok()?;
    let head = repo.head().ok()?;
    if !head.is_branch() {
        return None;
    }
    head.shorthand().map(|s| s.to_string())
}

pub(crate) fn worktree_paths(repo_path: &Path) -> Vec<PathBuf> {
    let listed = open_repo(repo_path)
        .ok()
        .and_then(|repo| repo.worktrees().ok().map(|names| (repo, names)));
    listed.map_or_else(Vec::new, |(repo, names)| {
        names
            .iter()
            .flatten()
            .filter_map(|name| repo.find_worktree(name).ok())
            .map(|worktree| worktree.path().to_path_buf())
            .collect()
    })
}

/// Linked worktrees on a branch, other than `repo_path` itself.
pub fn branch_worktrees(repo_path: &Path) -> Result<Vec<(String, PathBuf)>> {
    let repo = open_repo(repo_path)?;
    let names = repo.worktrees().map_err(|e| CoreError::OutputParse {
        program: "git2 worktrees".into(),
        detail: e.message().to_string(),
    })?;
    let own = dunce::canonicalize(repo_path).ok();
    let mut found = Vec::new();
    for name in names.iter().flatten() {
        let Ok(wt) = repo.find_worktree(name) else {
            continue;
        };
        if wt.validate().is_err() {
            continue;
        }
        let path = dunce::canonicalize(wt.path()).unwrap_or_else(|_| wt.path().to_path_buf());
        if own.as_ref() == Some(&path) {
            continue;
        }
        // Read HEAD through the `.git` pointer rather than opening a repository per worktree.
        let Some(branch) = linked_head_branch(&path) else {
            continue;
        };
        found.push((branch, path));
    }
    Ok(found)
}

pub fn linked_head_branch(worktree: &Path) -> Option<String> {
    let pointer = std::fs::read_to_string(worktree.join(".git")).ok()?;
    let admin = worktree.join(pointer.trim().strip_prefix("gitdir: ")?);
    let head = std::fs::read_to_string(admin.join("HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_string)
}

/// False when HEAD can't be read, which is not the same as being off a branch.
pub fn linked_head_detached(worktree: &Path) -> bool {
    let Some(pointer) = std::fs::read_to_string(worktree.join(".git")).ok() else {
        return false;
    };
    let Some(admin) = pointer.trim().strip_prefix("gitdir: ") else {
        return false;
    };
    std::fs::read_to_string(worktree.join(admin).join("HEAD"))
        .is_ok_and(|head| !head.starts_with("ref: "))
}

pub fn remote_to_web_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (host, path) = if let Some(rest) = raw
        .strip_prefix("ssh://")
        .or_else(|| raw.strip_prefix("git://"))
        .or_else(|| raw.strip_prefix("https://"))
        .or_else(|| raw.strip_prefix("http://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let host = host.split(':').next().unwrap_or(host);
        (host.to_string(), path.to_string())
    } else if let Some((authority, path)) = raw.split_once(':') {
        if path.contains('\\') {
            return None;
        }
        let host = authority.rsplit('@').next().unwrap_or(authority);
        (host.to_string(), path.to_string())
    } else {
        return None;
    };

    if !host.contains('.') {
        return None;
    }
    let path = path.trim_start_matches('/').trim_end_matches('/');
    let path = path.trim_suffix(".git");
    if path.is_empty() {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

fn remotes_of(dir: &Path) -> Option<Vec<(String, String, bool)>> {
    let repo = git2::Repository::discover(dir).ok()?;
    let config = repo.config().ok()?;
    let names = repo.remotes().ok()?;
    let remotes = names
        .iter()
        .flatten()
        .filter_map(|name| {
            let url = repo.find_remote(name).ok()?.url()?.to_string();
            let resolved = config
                .get_string(&format!("remote.{name}.gh-resolved"))
                .is_ok();
            Some((name.to_string(), url, resolved))
        })
        .collect();
    Some(remotes)
}

const NON_GITHUB_FORGES: [&str; 6] = [
    "gitlab.com",
    "bitbucket.org",
    "dev.azure.com",
    "visualstudio.com",
    "codeberg.org",
    "sr.ht",
];

pub(crate) struct GitHubRemote {
    name: String,
    host: String,
    pub(crate) path: String,
}

impl GitHubRemote {
    pub(crate) fn api_host(&self) -> Option<&str> {
        (self.host != "github.com" && !self.host.ends_with(".github.com"))
            .then_some(self.host.as_str())
    }
}

fn web_host_and_path(url: &str) -> Option<(String, String)> {
    let web = remote_to_web_url(url)?;
    let (host, path) = web.strip_prefix("https://")?.split_once('/')?;
    Some((host.to_ascii_lowercase(), path.to_string()))
}

fn on_other_forge(host: &str) -> bool {
    NON_GITHUB_FORGES.iter().any(|forge| {
        host.strip_suffix(forge)
            .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    })
}

fn github_remotes(remotes: &[(String, String, bool)]) -> Vec<GitHubRemote> {
    let rank = |name: &str| match name.to_ascii_lowercase().as_str() {
        "upstream" => 0,
        "github" => 1,
        "origin" => 2,
        _ => 3,
    };
    let mut ranked: Vec<_> = remotes.iter().collect();
    ranked.sort_by_key(|(name, _, resolved)| (!resolved, rank(name)));
    ranked
        .into_iter()
        .filter_map(|(name, url, _)| {
            let (host, path) = web_host_and_path(url)?;
            (!on_other_forge(&host)).then(|| GitHubRemote {
                name: name.clone(),
                host,
                path,
            })
        })
        .collect()
}

pub(crate) fn lookup_remotes(dir: &Path) -> Vec<GitHubRemote> {
    one_per_host(&remotes_of(dir).unwrap_or_default())
}

// WHY: a rename, an ssh alias or git's own config can hide where a remote leads, so this only orders
// the guesses, and the caller checks what a fetch brought.
pub(crate) fn remotes_by_guess(dir: &Path, repo: &crate::pr::Repository) -> Vec<String> {
    let path = format!("/{}/{}", repo.owner, repo.name).to_ascii_lowercase();
    let mut remotes = remotes_of(dir).unwrap_or_default();
    remotes.sort_by_key(|(_, url, _)| {
        let url = url.to_ascii_lowercase().replace(':', "/");
        let same_path = url.trim_suffix(".git").ends_with(&path);
        (!same_path, !url.contains(&repo.host))
    });
    remotes.into_iter().map(|(name, ..)| name).collect()
}

fn one_per_host(remotes: &[(String, String, bool)]) -> Vec<GitHubRemote> {
    let mut picked: Vec<GitHubRemote> = Vec::new();
    for remote in github_remotes(remotes) {
        if !picked.iter().any(|p| p.api_host() == remote.api_host()) {
            picked.push(remote);
        }
    }
    picked
}

pub(crate) fn has_github_remote(dir: &Path) -> bool {
    remotes_of(dir).is_some_and(|remotes| !github_remotes(&remotes).is_empty())
}

pub(crate) fn base_remote_web_url(dir: &Path) -> Option<String> {
    let remotes = remotes_of(dir)?;
    let base = github_remotes(&remotes).into_iter().next()?;
    Some(format!("https://{}/{}", base.host, base.path))
}

pub(crate) fn fork_owner(dir: &Path, branch: &str, base: &GitHubRemote) -> Option<String> {
    let repo = git2::Repository::discover(dir).ok()?;
    let config = repo.config().ok()?;
    let get = |key: &str| config.get_string(key).ok();
    // gh's `@{push}` resolves with no push config only under push.default current or matching,
    // and only once `refs/remotes/origin/<branch>` exists.
    let pushes_by_name = matches!(get("push.default").as_deref(), Some("current" | "matching"));
    let push = get(&format!("branch.{branch}.pushRemote"))
        .or_else(|| get("remote.pushDefault"))
        .or_else(|| get(&format!("branch.{branch}.remote")))
        .or_else(|| {
            let pushed = repo
                .find_reference(&format!("refs/remotes/origin/{branch}"))
                .is_ok();
            (pushes_by_name && pushed).then(|| "origin".to_string())
        })?;
    let (host, path) = web_host_and_path(repo.find_remote(&push).ok()?.url()?)?;
    (push != base.name && host == base.host && !path.eq_ignore_ascii_case(&base.path))
        .then(|| path.split('/').next().unwrap_or_default().to_string())
}

pub fn file_web_url(file_abs: &Path) -> Option<String> {
    let file_abs = file_abs.canonicalize().ok()?;
    let start = file_abs.parent().unwrap_or(&file_abs);
    let repo = git2::Repository::discover(start).ok()?;
    let workdir = repo.workdir()?.canonicalize().ok()?;
    let rel = file_abs
        .strip_prefix(&workdir)
        .ok()?
        .to_str()?
        .replace('\\', "/");
    if rel.is_empty() {
        return None;
    }
    let web = repo
        .find_remote("origin")
        .ok()
        .and_then(|r| r.url().map(str::to_string))
        .as_deref()
        .and_then(remote_to_web_url)?;
    let head = repo.head().ok()?;
    if !head.is_branch() {
        return None;
    }
    let branch = head.shorthand()?;
    Some(format!("{web}/blob/{branch}/{rel}"))
}

pub fn thoughts_repo_status(repo_path: &Path) -> Result<ThoughtsRepoStatus> {
    let repo = open_repo(repo_path)?;

    let dirty = repo
        .statuses(Some(&mut status_options()))
        .map(|s| s.len() as u32)
        .unwrap_or(0);

    let head = repo.head().ok();
    let branch = head
        .as_ref()
        .and_then(|h| h.shorthand())
        .map(|s| s.to_string());

    let (ahead, behind, has_remote) = (|| -> Option<(u32, u32, bool)> {
        let head_ref = head.as_ref()?;
        let local_oid = head_ref.target()?;
        let upstream = upstream_oid(&repo, head_ref)?;
        let (a, b) = repo.graph_ahead_behind(local_oid, upstream).ok()?;
        Some((a as u32, b as u32, true))
    })()
    .unwrap_or((0, 0, false));

    Ok(ThoughtsRepoStatus {
        branch,
        dirty,
        ahead,
        behind,
        has_remote,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    pub change: String,
    pub patch: String,
}

fn is_hyprlayer_internal(path: &str) -> bool {
    path == ".hyprlayer" || path.starts_with(".hyprlayer/")
}

fn worktree_diff_raw(repo: &git2::Repository) -> Result<git2::Diff<'_>> {
    let head_tree = repo.head().ok().and_then(|h| h.peel_to_tree().ok());
    let mut opts = git2::DiffOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .show_untracked_content(true);
    repo.diff_tree_to_workdir_with_index(head_tree.as_ref(), Some(&mut opts))
        .map_err(|e| CoreError::OutputParse {
            program: "git2 diff".into(),
            detail: e.message().to_string(),
        })
}

pub(crate) fn worktree_diff_line_counts(repo: &git2::Repository, changes: &[Change]) -> (u32, u32) {
    let Ok(diff) = worktree_diff_raw(repo) else {
        return (0, 0);
    };
    let index = repo.index().ok();
    let mut against_head: Vec<(Option<Side>, &str)> = Vec::new();
    let mut skipped: HashSet<&str> = HashSet::new();
    for c in changes {
        let edited = c.status.intersects(WT_ANY);
        match (c.old_path(), c.head) {
            (Some(from), Some(head)) => {
                if edited && !renames::still_similar(repo, from, head, &c.path) {
                    continue;
                }
                skipped.extend(c.renamed_from.as_deref());
                if edited || c.staged.map(|(oid, _)| oid) != Some(head.0) {
                    against_head.push((Some(head), &c.path));
                }
            }
            (None, head) if c.status.contains(git2::Status::CONFLICTED) => {
                against_head.push((head, &c.path));
            }
            _ => continue,
        }
        skipped.insert(&c.path);
    }

    let tally = |diff: &git2::Diff<'_>, skipped: &HashSet<&str>| -> (usize, usize) {
        diff.deltas()
            .enumerate()
            .filter(|(_, d)| {
                !hides_delta(index.as_ref(), d) && !skipped.contains(delta_path(d).as_str())
            })
            .filter_map(|(i, _)| git2::Patch::from_diff(diff, i).ok().flatten())
            .filter_map(|patch| patch.line_stats().ok())
            .fold((0, 0), |(a, d), (_, x, y)| (a + x, d + y))
    };
    let (mut additions, mut deletions) = tally(&diff, &skipped);
    if let Some(diff) = diff_from_head_at(repo, &against_head) {
        let (a, d) = tally(&diff, &HashSet::new());
        (additions, deletions) = (additions + a, deletions + d);
    }
    (additions as u32, deletions as u32)
}

fn diff_from_head_at<'r>(
    repo: &'r git2::Repository,
    entries: &[(Option<Side>, &str)],
) -> Option<git2::Diff<'r>> {
    if entries.is_empty() {
        return None;
    }
    let mut index = git2::Index::new().ok()?;
    let mut opts = git2::DiffOptions::new();
    opts.disable_pathspec_match(true)
        .include_untracked(true)
        .show_untracked_content(true);
    let zero = git2::IndexTime::new(0, 0);
    for &(head, path) in entries {
        opts.pathspec(path);
        let Some((id, mode)) = head else {
            continue;
        };
        index
            .add(&git2::IndexEntry {
                ctime: zero,
                mtime: zero,
                dev: 0,
                ino: 0,
                mode,
                uid: 0,
                gid: 0,
                file_size: 0,
                id,
                flags: 0,
                flags_extended: 0,
                path: path.as_bytes().to_vec(),
            })
            .ok()?;
    }
    repo.diff_index_to_workdir(Some(&index), Some(&mut opts))
        .ok()
}

pub fn worktree_diff(worktree: &Path) -> Result<Vec<FileDiff>> {
    let repo = open_repo(worktree)?;
    let diff = worktree_diff_raw(&repo)?;

    let mut files = Vec::new();
    for (idx, delta) in diff.deltas().enumerate() {
        let path = delta
            .new_file()
            .path()
            .or_else(|| delta.old_file().path())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if crate::worktree::is_thoughts_path(&path) || is_hyprlayer_internal(&path) {
            continue;
        }
        let patch = git2::Patch::from_diff(&diff, idx)
            .ok()
            .flatten()
            .and_then(|mut p| p.to_buf().ok())
            .map(|buf| String::from_utf8_lossy(&buf).to_string())
            .unwrap_or_default();
        files.push(FileDiff {
            path,
            change: delta_change(delta.status()).to_string(),
            patch,
        });
    }
    Ok(files)
}

const MAX_PROMPT_DIFF_CHARS: usize = 12_000;

#[derive(Debug, Clone, Default)]
pub struct PromptGitVars {
    pub changed_files: String,
    pub diff: String,
    pub last_commit: String,
}

pub fn prompt_git_vars(
    worktree: &Path,
    want_changed: bool,
    want_diff: bool,
    want_last: bool,
) -> PromptGitVars {
    let mut vars = PromptGitVars::default();
    let Ok(repo) = open_repo(worktree) else {
        return vars;
    };
    if want_last {
        vars.last_commit = repo
            .head()
            .ok()
            .and_then(|h| h.peel_to_commit().ok())
            .and_then(|c| c.summary().map(str::to_string))
            .unwrap_or_default();
    }
    if want_changed {
        vars.changed_files = match read_changes(&repo, git2::StatusShow::IndexAndWorkdir) {
            Ok(changes) => {
                let (adds, dels) = worktree_diff_line_counts(&repo, &changes);
                let n = changes.len();
                let plural = if n == 1 { "" } else { "s" };
                format!("{n} file{plural} (+{adds} −{dels})")
            }
            Err(e) => format!("unknown: {e}"),
        };
    }
    if want_diff {
        let files = worktree_diff(worktree).unwrap_or_default();
        let mut out = String::new();
        for f in &files {
            if out.len() + f.patch.len() > MAX_PROMPT_DIFF_CHARS {
                if out.is_empty() {
                    let end = f.patch.floor_char_boundary(MAX_PROMPT_DIFF_CHARS);
                    out.push_str(&f.patch[..end]);
                    out.push('\n');
                }
                out.push_str("… (diff truncated)");
                break;
            }
            out.push_str(&f.patch);
        }
        vars.diff = out;
    }
    vars
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFileEntry {
    pub path: String,
    pub change: String,
    pub old_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeGitStatus {
    pub staged: Vec<GitFileEntry>,
    pub unstaged: Vec<GitFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSides {
    pub original: String,
    pub modified: String,
    pub original_exists: bool,
    pub modified_exists: bool,
    pub original_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

const MAX_COMMITS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitEntry {
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub time_ms: f64,
}

pub(crate) fn is_excluded(path: &str) -> bool {
    crate::worktree::is_thoughts_path(path) || is_hyprlayer_internal(path)
}

pub(crate) fn git_err(program: &str, e: git2::Error) -> CoreError {
    if e.class() == git2::ErrorClass::Index && e.message().contains("extension: 'sdir'") {
        return CoreError::SparseIndexUnsupported;
    }
    CoreError::OutputParse {
        program: program.to_string(),
        detail: e.message().to_string(),
    }
}

pub(crate) fn is_confined(rel: &Path) -> bool {
    use std::path::Component;
    rel.components().all(|c| match c {
        Component::CurDir => true,
        // WHY: on Windows a `:` in a plain name opens an alternate data stream, as in `file:stream`.
        Component::Normal(name) => !(cfg!(windows) && name.to_string_lossy().contains(':')),
        _ => false,
    }) && (!cfg!(windows) || stays_on_disk(rel))
}

// WHY: Windows turns a reserved name such as `NUL` into a device in any folder; which names depends on its version.
fn stays_on_disk(rel: &Path) -> bool {
    let root = Path::new(r"C:\");
    std::path::absolute(root.join(rel)).is_ok_and(|full| full.starts_with(root))
}

pub(crate) fn safe_join(worktree: &Path, rel: &str) -> Result<PathBuf> {
    let rel_path = Path::new(rel);
    if !is_confined(rel_path) {
        return Err(CoreError::InvalidPath {
            path: rel.to_string(),
        });
    }
    Ok(worktree.join(rel_path))
}

fn first_change(s: git2::Status, flags: &[(git2::Status, &'static str)]) -> Option<&'static str> {
    flags
        .iter()
        .find(|(flag, _)| s.contains(*flag))
        .map(|(_, label)| *label)
}

fn staged_change(s: git2::Status) -> Option<&'static str> {
    first_change(
        s,
        &[
            (git2::Status::INDEX_RENAMED, "renamed"),
            (git2::Status::INDEX_NEW, "added"),
            (git2::Status::INDEX_MODIFIED, "modified"),
            (git2::Status::INDEX_DELETED, "deleted"),
            (git2::Status::INDEX_TYPECHANGE, "typechange"),
        ],
    )
}

fn unstaged_change(s: git2::Status) -> Option<&'static str> {
    first_change(
        s,
        &[
            (git2::Status::CONFLICTED, "conflict"),
            (git2::Status::WT_RENAMED, "renamed"),
            (git2::Status::WT_NEW, "untracked"),
            (git2::Status::WT_MODIFIED, "modified"),
            (git2::Status::WT_DELETED, "deleted"),
            (git2::Status::WT_TYPECHANGE, "typechange"),
        ],
    )
}

fn delta_change(status: git2::Delta) -> &'static str {
    match status {
        git2::Delta::Added | git2::Delta::Untracked => "added",
        git2::Delta::Deleted => "deleted",
        git2::Delta::Renamed => "renamed",
        git2::Delta::Modified => "modified",
        git2::Delta::Typechange => "typechange",
        _ => "other",
    }
}

pub(crate) fn delta_old_path(delta: &git2::DiffDelta<'_>, new_path: &str) -> Option<String> {
    if delta.status() != git2::Delta::Renamed {
        return None;
    }
    let old = delta.old_file().path()?.to_string_lossy().to_string();
    (old != new_path).then_some(old)
}

fn is_tracked(repo: &git2::Repository, rel: &str) -> bool {
    let p = Path::new(rel);
    repo.index().is_ok_and(|i| i.get_path(p, 0).is_some())
        || repo
            .head()
            .and_then(|h| h.peel_to_tree())
            .is_ok_and(|t| t.get_path(p).is_ok())
}

fn excluded_from_actions(repo: &git2::Repository, rel: &str) -> bool {
    crate::worktree::is_thoughts_path(rel) || (is_app_internal(rel) && !is_tracked(repo, rel))
}

fn included_paths(repo: &git2::Repository, rels: &[String]) -> Vec<String> {
    rels.iter()
        .filter(|r| !excluded_from_actions(repo, r))
        .cloned()
        .collect()
}

pub fn worktree_git_status(worktree: &Path) -> Result<WorktreeGitStatus> {
    let repo = open_repo(worktree)?;
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    for c in read_changes(&repo, git2::StatusShow::IndexAndWorkdir)? {
        if let Some(change) = staged_change(c.status) {
            let change = if c.copied_from.is_some() {
                "copied"
            } else {
                change
            };
            staged.push(GitFileEntry {
                path: c.path.clone(),
                change: change.to_string(),
                old_path: c.old_path().map(str::to_string),
            });
        }
        if let Some(change) = unstaged_change(c.status) {
            unstaged.push(GitFileEntry {
                path: c.path,
                change: change.to_string(),
                old_path: None,
            });
        }
    }
    Ok(WorktreeGitStatus { staged, unstaged })
}

pub fn stage_files(worktree: &Path, rels: &[String]) -> Result<()> {
    let repo = open_repo(worktree)?;
    let mut index = repo.index().map_err(|e| git_err("git2 index", e))?;
    for rel in rels {
        let rel = rel.trim_end_matches('/');
        if excluded_from_actions(&repo, rel) {
            continue;
        }
        let abs = safe_join(worktree, rel)?;
        let p = Path::new(rel);
        if abs.exists() {
            index.add_path(p).map_err(|e| git_err("git2 add", e))?;
        } else {
            index
                .remove_path(p)
                .map_err(|e| git_err("git2 remove", e))?;
        }
    }
    index.write().map_err(|e| git_err("git2 index write", e))?;
    Ok(())
}

pub fn unstage_files(worktree: &Path, rels: &[String]) -> Result<()> {
    let repo = open_repo(worktree)?;
    let mut owned = included_paths(&repo, rels);
    let sources: Vec<String> = read_changes(&repo, git2::StatusShow::Index)?
        .into_iter()
        .filter(|c| owned.contains(&c.path))
        .filter_map(|c| c.renamed_from)
        .collect();
    owned.extend(sources);
    if owned.is_empty() {
        return Ok(());
    }
    reset_index_to_head(&repo, &owned)
}

fn reset_index_to_head(repo: &git2::Repository, rels: &[String]) -> Result<()> {
    match repo.head().and_then(|h| h.peel(git2::ObjectType::Commit)) {
        Ok(commit_obj) => repo
            .reset_default(Some(&commit_obj), rels.iter().map(|s| s.as_str()))
            .map_err(|e| git_err("git2 reset", e)),
        Err(_) => {
            let mut index = repo.index().map_err(|e| git_err("git2 index", e))?;
            for rel in rels {
                let _ = index.remove_path(Path::new(rel));
            }
            index.write().map_err(|e| git_err("git2 index write", e))
        }
    }
}

fn refuse(path: &str, reason: &str) -> CoreError {
    CoreError::DiscardRefused {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

fn is_nested_repo(abs: &Path) -> bool {
    abs.is_dir() && abs.join(".git").exists()
}

pub fn discard_files(worktree: &Path, rels: &[String]) -> Result<()> {
    let repo = open_repo(worktree)?;
    let changes = read_changes(&repo, git2::StatusShow::IndexAndWorkdir)?;
    let mut picked = Vec::new();
    for rel in included_paths(&repo, rels) {
        safe_join(worktree, &rel)?;
        if let Some(c) = changes.iter().find(|c| c.path == rel) {
            picked.push(c);
        }
    }
    let (unstaged, staged): (Vec<&Change>, Vec<&Change>) =
        picked.into_iter().partition(|c| c.unstaged());
    for c in &unstaged {
        if c.status.contains(git2::Status::WT_NEW) && is_nested_repo(&worktree.join(&c.path)) {
            return Err(refuse(
                &c.path,
                "it is a git repository of its own; delete it by hand if you mean to",
            ));
        }
    }
    check_revert(worktree, &staged)?;

    let index = repo.index().map_err(|e| git_err("git2 index", e))?;
    for c in unstaged.iter().filter(|c| c.gitlink) {
        if let Some(e) = index.get_path(Path::new(&c.path), 0) {
            check_out_gitlink(&repo, worktree, &c.path, e.id)?;
        }
    }
    let restore: Vec<&str> = unstaged
        .iter()
        .filter(|c| !c.gitlink && !c.status.contains(git2::Status::WT_NEW))
        .map(|c| c.path.as_str())
        .collect();
    if !restore.is_empty() {
        let mut index = repo.index().map_err(|e| git_err("git2 index", e))?;
        let mut checkout = git2::build::CheckoutBuilder::new();
        checkout.force();
        for path in &restore {
            unlink_symlinks(worktree, path)?;
            checkout.path(path);
        }
        repo.checkout_index(Some(&mut index), Some(&mut checkout))
            .map_err(|e| git_err("git2 checkout", e))?;
    }
    for c in unstaged
        .iter()
        .filter(|c| c.status.contains(git2::Status::WT_NEW))
    {
        remove_untracked(worktree, &c.path)?;
    }
    revert_to_head(&repo, worktree, &staged)
}

fn remove_untracked(worktree: &Path, rel: &str) -> Result<()> {
    if symlinked_ancestor(worktree, rel).is_some() {
        return Ok(());
    }
    let abs = &worktree.join(rel);
    if abs.is_dir() {
        std::fs::remove_dir_all(abs)?;
    } else if abs.exists() || abs.is_symlink() {
        std::fs::remove_file(abs)?;
    }
    Ok(())
}

fn symlinked_ancestor(worktree: &Path, rel: &str) -> Option<PathBuf> {
    let mut abs = worktree.to_path_buf();
    let mut parts = Path::new(rel).components().peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        abs.push(part);
        if abs.is_symlink() {
            return Some(abs);
        }
    }
    None
}

// libgit2's forced checkout writes through a symlink at the path or at one of its parents.
fn unlink_symlinks(worktree: &Path, rel: &str) -> Result<()> {
    if let Some(link) = symlinked_ancestor(worktree, rel) {
        std::fs::remove_file(link)?;
    }
    let abs = worktree.join(rel);
    if abs.is_symlink() {
        std::fs::remove_file(abs)?;
    }
    Ok(())
}

fn check_revert(worktree: &Path, changes: &[&Change]) -> Result<()> {
    for c in changes {
        let Some(from) = &c.renamed_from else {
            continue;
        };
        if c.gitlink {
            return Err(refuse(
                &c.path,
                &format!("it is a moved submodule; move it back to {from} with git mv"),
            ));
        }
        let source = worktree.join(from);
        if source.exists() || source.is_symlink() {
            return Err(refuse(
                from,
                "restoring the renamed file would overwrite it; move it aside first",
            ));
        }
    }
    Ok(())
}

fn revert_to_head(repo: &git2::Repository, worktree: &Path, changes: &[&Change]) -> Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let head = repo.head().ok().and_then(|h| h.peel_to_tree().ok());
    let in_head = |p: &str| head.as_ref().and_then(|t| t.get_path(Path::new(p)).ok());

    for c in changes.iter().filter(|c| c.gitlink) {
        if let Some(entry) = in_head(&c.path) {
            check_out_gitlink(repo, worktree, &c.path, entry.id())?;
        }
    }
    let mut paths: Vec<String> = Vec::new();
    let mut dropped: Vec<&str> = Vec::new();
    for c in changes {
        if c.gitlink && in_head(&c.path).is_none() {
            dropped.push(&c.path);
            continue;
        }
        paths.push(c.path.clone());
        paths.extend(c.renamed_from.clone());
    }
    if !dropped.is_empty() {
        let mut index = repo.index().map_err(|e| git_err("git2 index", e))?;
        for path in &dropped {
            index
                .remove_path(Path::new(path))
                .map_err(|e| git_err("git2 remove", e))?;
        }
        index.write().map_err(|e| git_err("git2 index write", e))?;
    }
    if paths.is_empty() {
        return Ok(());
    }
    reset_index_to_head(repo, &paths)?;

    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    let mut any = false;
    for path in &paths {
        match in_head(path) {
            Some(entry) if is_gitlink(&entry) => {}
            Some(_) => {
                unlink_symlinks(worktree, path)?;
                checkout.path(path);
                any = true;
            }
            None => remove_untracked(worktree, path)?,
        }
    }
    if any {
        repo.checkout_head(Some(&mut checkout))
            .map_err(|e| git_err("git2 checkout", e))?;
    }
    Ok(())
}

fn is_gitlink(entry: &git2::TreeEntry<'_>) -> bool {
    entry.filemode() == i32::from(git2::FileMode::Commit)
}

fn check_out_gitlink(
    repo: &git2::Repository,
    worktree: &Path,
    rel: &str,
    oid: git2::Oid,
) -> Result<()> {
    let err = |e| git_err("git2 submodule checkout", e);
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.safe();
    let sub = match git2::Repository::open(worktree.join(rel)) {
        Ok(sub) => sub,
        Err(_) => {
            checkout.recreate_missing(true);
            match reattach_submodule_checkout(repo, worktree, rel)? {
                Some(sub) => sub,
                None => return Ok(()),
            }
        }
    };
    let commit = sub.find_commit(oid).map_err(err)?;
    sub.checkout_tree(commit.as_object(), Some(&mut checkout))
        .map_err(err)?;
    sub.set_head_detached(oid).map_err(err)
}

fn reattach_submodule_checkout(
    repo: &git2::Repository,
    worktree: &Path,
    rel: &str,
) -> Result<Option<git2::Repository>> {
    let err = |e| git_err("git2 submodule checkout", e);
    let abs = worktree.join(rel);
    let name = repo
        .find_submodule(rel)
        .ok()
        .and_then(|s| s.name().map(str::to_string))
        .unwrap_or_else(|| rel.to_string());
    let gitdir = common_dir(repo).join("modules").join(name);
    std::fs::create_dir_all(&abs)?;
    if !gitdir.is_dir() {
        return Ok(None);
    }
    let up = "../".repeat(Path::new(rel).components().count());
    let pointer = gitdir
        .strip_prefix(worktree)
        .map(|p| format!("{up}{}", p.display()))
        .unwrap_or_else(|_| gitdir.display().to_string());
    std::fs::write(abs.join(".git"), format!("gitdir: {pointer}\n"))?;
    let sub = git2::Repository::open(&gitdir).map_err(err)?;
    sub.set_workdir(&abs, false).map_err(err)?;
    Ok(Some(sub))
}

fn reverts_on_discard(c: &Change) -> bool {
    !c.gitlink && c.tracked() && !c.status.contains(git2::Status::WT_NEW)
}

pub(crate) fn checkout_blockers(worktree: &Path) -> Result<u32> {
    let changes = read_changes(&open_repo(worktree)?, git2::StatusShow::IndexAndWorkdir)?;
    Ok(changes.iter().filter(|c| reverts_on_discard(c)).count() as u32)
}

pub fn discard_tracked_changes(worktree: &Path) -> Result<u32> {
    let repo = open_repo(worktree)?;
    let changes = read_changes(&repo, git2::StatusShow::IndexAndWorkdir)?;
    let picked: Vec<&Change> = changes.iter().filter(|c| reverts_on_discard(c)).collect();
    if picked.is_empty() {
        return Ok(0);
    }
    check_revert(worktree, &picked)?;
    revert_to_head(&repo, worktree, &picked)?;
    Ok(picked.len() as u32)
}

fn subproject_text(oid: git2::Oid) -> String {
    format!("Subproject commit {oid}\n")
}

fn tree_blob_text(repo: &git2::Repository, tree: &git2::Tree, rel: &Path) -> Option<String> {
    let entry = tree.get_path(rel).ok()?;
    if is_gitlink(&entry) {
        return Some(subproject_text(entry.id()));
    }
    let blob = repo.find_blob(entry.id()).ok()?;
    Some(String::from_utf8_lossy(blob.content()).to_string())
}

fn head_blob_text(repo: &git2::Repository, rel: &Path) -> Option<String> {
    let tree = repo.head().ok()?.peel_to_tree().ok()?;
    tree_blob_text(repo, &tree, rel)
}

fn index_blob_text(repo: &git2::Repository, rel: &Path) -> Option<String> {
    let index = repo.index().ok()?;
    let entry = index.get_path(rel, 0)?;
    if entry.mode == u32::from(git2::FileMode::Commit) {
        return Some(subproject_text(entry.id));
    }
    let blob = repo.find_blob(entry.id).ok()?;
    Some(String::from_utf8_lossy(blob.content()).to_string())
}

fn workdir_text(repo: &git2::Repository, abs: &Path, rel: &str) -> Option<String> {
    if abs.is_dir() {
        return checked_out_head(repo.workdir()?, rel).map(subproject_text);
    }
    let bytes = std::fs::read(abs).ok()?;
    Some(String::from_utf8_lossy(&bytes).to_string())
}

pub fn worktree_file_sides(worktree: &Path, rel: &str, staged: bool) -> Result<FileSides> {
    let abs = safe_join(worktree, rel)?;
    let repo = open_repo(worktree)?;
    let p = Path::new(rel);

    let original_path = if staged {
        read_changes(&repo, git2::StatusShow::Index)?
            .into_iter()
            .find(|c| c.path == rel)
            .and_then(|c| c.old_path().map(str::to_string))
    } else {
        None
    };
    let (original, modified) = if staged {
        let original_p = original_path.as_deref().map_or(p, Path::new);
        (head_blob_text(&repo, original_p), index_blob_text(&repo, p))
    } else {
        let original = index_blob_text(&repo, p).or_else(|| head_blob_text(&repo, p));
        (original, workdir_text(&repo, &abs, rel))
    };

    Ok(FileSides {
        original_exists: original.is_some(),
        modified_exists: modified.is_some(),
        original: original.unwrap_or_default(),
        modified: modified.unwrap_or_default(),
        original_path,
    })
}

pub fn list_dir(worktree: &Path, rel: &str) -> Result<Vec<DirEntry>> {
    let dir = if rel.is_empty() {
        worktree.to_path_buf()
    } else {
        safe_join(worktree, rel)?
    };
    let repo = open_repo(worktree).ok();

    let mut entries = Vec::new();
    for ent in std::fs::read_dir(&dir)? {
        let ent = ent?;
        let name = ent.file_name().to_string_lossy().to_string();
        if name == ".git" {
            continue;
        }
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if is_excluded(&child_rel) {
            continue;
        }
        if let Some(repo) = repo.as_ref()
            && repo.is_path_ignored(Path::new(&child_rel)).unwrap_or(false)
        {
            continue;
        }
        let is_dir = ent.file_type().map(|t| t.is_dir()).unwrap_or(false);
        entries.push(DirEntry {
            name,
            path: child_rel,
            is_dir,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

pub fn search_files(worktree: &Path, query: &str, limit: usize) -> Result<Vec<String>> {
    const MAX_VISITED: usize = 20_000;

    let repo = open_repo(worktree).ok();
    let needle = query.to_lowercase();

    let mut scored: Vec<(i32, String)> = Vec::new();

    let walker = walkdir::WalkDir::new(worktree)
        .min_depth(1)
        .into_iter()
        .filter_entry(|e| e.file_name() != ".git")
        .flatten()
        .take(MAX_VISITED);

    for entry in walker {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel_path) = entry.path().strip_prefix(worktree) else {
            continue;
        };
        let rel = rel_path.to_string_lossy().replace('\\', "/");
        if is_excluded(&rel) {
            continue;
        }
        if let Some(repo) = repo.as_ref()
            && repo.is_path_ignored(rel_path).unwrap_or(false)
        {
            continue;
        }
        if let Some(score) = subsequence_score(&rel, &needle) {
            scored.push((score, rel));
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.len().cmp(&b.1.len())));
    scored.truncate(limit);
    Ok(scored.into_iter().map(|(_, p)| p).collect())
}

fn subsequence_score(path: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let lower = path.to_lowercase();
    if let Some(pos) = lower.find(needle) {
        let filename_start = lower.rfind('/').map(|s| s + 1).unwrap_or(0);
        let in_filename = pos >= filename_start;
        return Some(1000 + if in_filename { 500 } else { 0 } - pos as i32);
    }
    let mut chars = needle.chars();
    let mut current = chars.next();
    for c in lower.chars() {
        if Some(c) == current {
            current = chars.next();
            if current.is_none() {
                return Some(100 - path.len() as i32);
            }
        }
    }
    None
}

pub fn read_text_file(worktree: &Path, rel: &str) -> Result<String> {
    let abs = safe_join(worktree, rel)?;
    let meta = std::fs::metadata(&abs)?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(CoreError::OutputParse {
            program: "read_file".to_string(),
            detail: format!("file is {} bytes (max {MAX_FILE_BYTES})", meta.len()),
        });
    }
    let bytes = std::fs::read(&abs)?;
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

pub fn file_mtime_ms(worktree: &Path, rel: &str) -> Result<f64> {
    let abs = safe_join(worktree, rel)?;
    let modified = std::fs::metadata(&abs)?.modified()?;
    Ok(modified
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0))
}

pub fn write_text_file(worktree: &Path, rel: &str, content: &str) -> Result<()> {
    let abs = safe_join(worktree, rel)?;
    let name = abs
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| CoreError::InvalidPath {
            path: rel.to_string(),
        })?;
    let tmp = abs.with_file_name(format!(".{name}.hyprtmp"));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, &abs)?;
    Ok(())
}

pub fn list_commits(worktree: &Path, base_branch: &str) -> Result<Vec<CommitEntry>> {
    let repo = open_repo(worktree)?;
    let mut walk = repo.revwalk().map_err(|e| git_err("git2 revwalk", e))?;
    walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)
        .map_err(|e| git_err("git2 revwalk sort", e))?;
    if walk.push_head().is_err() {
        return Ok(Vec::new());
    }

    let Some(base) = repo
        .revparse_single(base_branch)
        .and_then(|o| o.peel_to_commit())
        .ok()
        .map(|c| c.id())
    else {
        return Ok(Vec::new());
    };
    if walk.hide(base).is_err() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    for oid in walk.flatten().take(MAX_COMMITS) {
        let Ok(commit) = repo.find_commit(oid) else {
            continue;
        };
        let author = commit.author();
        out.push(CommitEntry {
            sha: oid.to_string(),
            subject: commit.summary().unwrap_or_default().to_string(),
            author: author.name().unwrap_or_default().to_string(),
            time_ms: author.when().seconds() as f64 * 1000.0,
        });
    }
    Ok(out)
}

fn commit_at<'r>(repo: &'r git2::Repository, sha: &str) -> Result<git2::Commit<'r>> {
    repo.revparse_single(sha)
        .and_then(|o| o.peel_to_commit())
        .map_err(|e| git_err("git2 commit", e))
}

pub fn commit_files(worktree: &Path, sha: &str) -> Result<Vec<GitFileEntry>> {
    let repo = open_repo(worktree)?;
    let commit = commit_at(&repo, sha)?;
    let diff = commit_diff(&repo, &commit)?;

    let mut files = Vec::new();
    for delta in diff.deltas() {
        let path = delta
            .new_file()
            .path()
            .or_else(|| delta.old_file().path())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if path.is_empty() || is_excluded(&path) {
            continue;
        }
        files.push(GitFileEntry {
            old_path: delta_old_path(&delta, &path),
            path,
            change: delta_change(delta.status()).to_string(),
        });
    }
    Ok(files)
}

fn commit_diff<'r>(
    repo: &'r git2::Repository,
    commit: &git2::Commit<'_>,
) -> Result<git2::Diff<'r>> {
    let tree = commit.tree().map_err(|e| git_err("git2 commit tree", e))?;
    let parent_tree = commit.parent(0).ok().and_then(|p| p.tree().ok());
    let mut diff = repo
        .diff_tree_to_tree(parent_tree.as_ref(), Some(&tree), None)
        .map_err(|e| git_err("git2 commit diff", e))?;
    diff.find_similar(None)
        .map_err(|e| git_err("git2 commit rename detection", e))?;
    Ok(diff)
}

pub(crate) fn renamed_from(diff: &git2::Diff<'_>, rel: &str) -> Option<String> {
    diff.deltas().find_map(|delta| {
        (delta.new_file().path() == Some(Path::new(rel)))
            .then(|| delta_old_path(&delta, rel))
            .flatten()
    })
}

pub fn commit_file_sides(worktree: &Path, sha: &str, rel: &str) -> Result<FileSides> {
    let repo = open_repo(worktree)?;
    let commit = commit_at(&repo, sha)?;
    let p = Path::new(rel);

    let original_path = commit_diff(&repo, &commit)
        .ok()
        .and_then(|diff| renamed_from(&diff, rel));
    let original_p = original_path.as_deref().map_or(p, Path::new);

    let modified = commit
        .tree()
        .ok()
        .and_then(|t| tree_blob_text(&repo, &t, p));
    let original = commit
        .parent(0)
        .ok()
        .and_then(|parent| parent.tree().ok())
        .and_then(|t| tree_blob_text(&repo, &t, original_p));

    Ok(FileSides {
        original_exists: original.is_some(),
        modified_exists: modified.is_some(),
        original: original.unwrap_or_default(),
        modified: modified.unwrap_or_default(),
        original_path,
    })
}
