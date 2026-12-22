use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::process::Exec;

/// WHY: `Path::join` replaces the path with a part that has a prefix (`~/D:x` on Windows), dropping the home.
pub fn expand_user_path(raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    let rest = raw
        .strip_prefix('~')
        .filter(|rest| rest.is_empty() || rest.starts_with(std::path::is_separator));
    match (rest, home) {
        (Some(rest), Some(home)) => rest
            .split(std::path::is_separator)
            .filter(|part| !part.is_empty())
            .try_fold(home.to_path_buf(), |path, part| {
                let joined = path.join(part);
                joined.starts_with(&path).then_some(joined)
            })
            .ok_or_else(|| CoreError::PathLeavesHome {
                path: raw.to_string(),
            }),
        _ => Ok(PathBuf::from(raw)),
    }
}

pub fn repo_name_from_url(source: &str) -> Option<String> {
    let trimmed = source.trim().trim_end_matches(['/', '\\']);
    let last = trimmed.rsplit(['/', '\\', ':']).next().unwrap_or(trimmed);
    let name = last.trim_suffix(".git").trim();
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    Some(name.to_string())
}

pub async fn origin_url(git: &Path, repo: &Path, overlay: &[(String, String)]) -> Option<String> {
    let out = Exec::new(git)
        .arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "origin"])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(15))
        .run()
        .await
        .ok()?;
    let url = out.stdout.trim();
    (!url.is_empty()).then(|| url.to_string())
}

pub async fn clone_repo(
    git: &Path,
    source: &str,
    dest: &Path,
    overlay: &[(String, String)],
) -> Result<()> {
    if dest.exists() {
        return Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("a repository already exists at {}", dest.display()),
        )));
    }
    if let Some(parent) = dest.parent() {
        // Named, because the bare `?` here reported "Permission denied (os
        // error 13)" with nothing to act on. A client path sent to a remote
        // server lands exactly here — `/Users/...` on a Linux host fails at the
        // unwritable root — and the path is the whole diagnosis. `kind` is
        // preserved: callers match `AlreadyExists` on it.
        std::fs::create_dir_all(parent).map_err(|e| {
            CoreError::Io(std::io::Error::new(
                e.kind(),
                format!("could not create {}: {e}", parent.display()),
            ))
        })?;
    }
    let dest_str = dest.to_str().ok_or_else(|| CoreError::OutputParse {
        program: "git clone".into(),
        detail: "destination path is not valid UTF-8".into(),
    })?;
    Exec::new(git)
        .args(["clone", source, dest_str])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(600))
        .run()
        .await?;
    Ok(())
}

pub async fn init_repo(
    git: &Path,
    dest: &Path,
    branch: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    let dest_str = dest.to_str().ok_or_else(|| CoreError::OutputParse {
        program: "git init".into(),
        detail: "destination path is not valid UTF-8".into(),
    })?;
    Exec::new(git)
        .args(["init", "-b", branch, dest_str])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await?;
    Ok(())
}

pub async fn init_repo_with_commit(
    git: &Path,
    dest: &Path,
    branch: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    let dest_str = dest.to_str().ok_or_else(|| CoreError::OutputParse {
        program: "git init".into(),
        detail: "destination path is not valid UTF-8".into(),
    })?;
    Exec::new(git)
        .args(["init", "-b", branch, dest_str])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await?;
    commit_empty_initial(git, dest, overlay).await
}

pub async fn commit_empty_initial(
    git: &Path,
    repo: &Path,
    overlay: &[(String, String)],
) -> Result<()> {
    let repo_str = repo.to_str().ok_or_else(|| CoreError::OutputParse {
        program: "git commit".into(),
        detail: "repository path is not valid UTF-8".into(),
    })?;
    let commit = [
        "-C",
        repo_str,
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "Initial commit",
    ];
    if Exec::new(git)
        .args(commit)
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await
        .is_err()
    {
        Exec::new(git)
            .args([
                "-C",
                repo_str,
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=hyprlayer",
                "-c",
                "user.email=hyprlayer@localhost",
                "commit",
                "--allow-empty",
                "-m",
                "Initial commit",
            ])
            .envs(overlay.iter().cloned())
            .timeout(Duration::from_secs(30))
            .run()
            .await?;
    }
    Ok(())
}

pub async fn stage_all(git: &Path, repo: &Path, overlay: &[(String, String)]) -> Result<()> {
    Exec::new(git)
        .arg("-C")
        .arg(repo)
        .args(["add", "-A"])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(60))
        .run()
        .await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GitignoreTemplate {
    Node,
    Rust,
    Python,
    Go,
}

impl GitignoreTemplate {
    pub fn body(self) -> &'static str {
        match self {
            GitignoreTemplate::Node => {
                "node_modules/\ndist/\nbuild/\ncoverage/\n.env\n.env.local\nnpm-debug.log*\nyarn-error.log*\n.DS_Store\n"
            }
            GitignoreTemplate::Rust => "target/\nCargo.lock.orig\n**/*.rs.bk\n.env\n.DS_Store\n",
            GitignoreTemplate::Python => {
                "__pycache__/\n*.py[cod]\n.venv/\nvenv/\n.pytest_cache/\n.mypy_cache/\ndist/\nbuild/\n*.egg-info/\n.env\n.DS_Store\n"
            }
            GitignoreTemplate::Go => "bin/\nvendor/\n*.exe\n*.test\n*.out\n.env\n.DS_Store\n",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scaffold {
    pub readme: bool,
    pub gitignore: Option<GitignoreTemplate>,
}

pub fn write_scaffold(dir: &Path, project: &str, scaffold: &Scaffold) -> Result<Vec<String>> {
    let mut written = Vec::new();
    let mut put = |name: &str, body: String| -> Result<()> {
        let path = dir.join(name);
        if path.exists() {
            return Ok(());
        }
        std::fs::write(&path, body)?;
        written.push(name.to_string());
        Ok(())
    };
    if scaffold.readme {
        put("README.md", format!("# {project}\n"))?;
    }
    if let Some(t) = scaffold.gitignore {
        put(".gitignore", t.body().to_string())?;
    }
    Ok(written)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GithubOwnerKind {
    User,
    Organization,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubOwner {
    pub login: String,
    pub kind: GithubOwnerKind,
}

#[derive(Deserialize)]
struct ApiLogin {
    login: String,
}

async fn gh_json<T: serde::de::DeserializeOwned>(
    gh: &Path,
    endpoint: &str,
    overlay: &[(String, String)],
) -> Result<T> {
    let out = Exec::new(gh)
        .args(["api", endpoint])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await?;
    serde_json::from_str(&out.stdout).map_err(|e| CoreError::OutputParse {
        program: format!("gh api {endpoint}"),
        detail: e.to_string(),
    })
}

// `gh` reports "you are not signed in" and "GitHub is unreachable" through the
// same non-zero exit, so the two have to be told apart by wording. Anything
// unmatched is treated as reachable-but-broken, because claiming the user is
// signed out is the answer that silently drops the GitHub half of a create.
pub fn is_github_auth_failure(stderr: &str) -> bool {
    let low = stderr.to_lowercase();
    low.contains("gh auth login")
        || low.contains("not logged in")
        || low.contains("no oauth token")
        || low.contains("authentication required")
        || low.contains("bad credentials")
        || low.contains("http 401")
}

pub async fn github_owners(gh: &Path, overlay: &[(String, String)]) -> Result<Vec<GithubOwner>> {
    let me: ApiLogin = gh_json(gh, "user", overlay).await?;
    let mut owners = vec![GithubOwner {
        login: me.login,
        kind: GithubOwnerKind::User,
    }];
    let orgs: Vec<ApiLogin> = gh_json(gh, "user/orgs?per_page=100", overlay)
        .await
        .unwrap_or_default();
    owners.extend(orgs.into_iter().map(|o| GithubOwner {
        login: o.login,
        kind: GithubOwnerKind::Organization,
    }));
    Ok(owners)
}

// GitHub silently rewrites anything outside [A-Za-z0-9._-] to a dash rather
// than rejecting it, so a name accepted verbatim here would create a remote
// whose name no longer matches the folder on disk.
pub fn github_repo_name(name: &str) -> String {
    let mapped: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut out = String::with_capacity(mapped.len());
    let mut last_dash = false;
    for c in mapped.chars() {
        if c == '-' {
            if !last_dash && !out.is_empty() {
                out.push(c);
            }
            last_dash = true;
        } else {
            out.push(c);
            last_dash = false;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

pub fn is_reserved_repo_name(name: &str) -> bool {
    matches!(name, "" | "." | ".." | ".git")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubFailure {
    pub code: &'static str,
    pub message: String,
    pub remedy: Option<String>,
}

// Wording verified against gh 2.98.0 / the GitHub GraphQL API on 2026-08-29;
// an unrecognised failure keeps gh's own words rather than guessing.
pub fn classify_github_failure(stderr: &str, owner: &str, name: &str) -> GithubFailure {
    let raw = stderr.trim();
    let low = raw.to_lowercase();
    let fail = |code, message: String, remedy: Option<&str>| GithubFailure {
        code,
        message,
        remedy: remedy.map(str::to_string),
    };

    if low.contains("name already exists") {
        return fail(
            "github_name_taken",
            format!("`{owner}/{name}` already exists on GitHub."),
            Some(
                "Choose a different project name, or add the existing repository as a project instead.",
            ),
        );
    }
    if low.contains("name is reserved") || low.contains("name is invalid") {
        return fail(
            "github_name_invalid",
            format!("GitHub won't accept `{name}` as a repository name."),
            Some("Use letters, digits, dots, dashes or underscores."),
        );
    }
    if low.contains("saml") || low.contains("oauth app access restrictions") {
        return fail(
            "github_sso",
            format!("Your GitHub token isn't authorized for the `{owner}` organization."),
            Some(
                "Run `gh auth login` again and authorize the organization, or approve the token in the org's SSO settings.",
            ),
        );
    }
    if low.contains("does not have the correct permissions")
        || low.contains("resource not accessible")
        || low.contains("must have admin rights")
        || low.contains("permission")
    {
        return fail(
            "github_forbidden",
            format!("Your account can't create repositories in `{owner}`."),
            Some(
                "Pick a different owner, or ask an organization admin for repository-creation rights.",
            ),
        );
    }
    if low.contains("error connecting")
        || low.contains("check your internet connection")
        || low.contains("dial tcp")
        || low.contains("no such host")
        || low.contains("timeout")
    {
        return fail(
            "github_unreachable",
            "Couldn't reach GitHub.".into(),
            Some(
                "Check your internet connection, then try again. The project is already created locally.",
            ),
        );
    }
    if low.contains("gh auth login") || low.contains("authentication") || low.contains("not logged")
    {
        return fail(
            "github_auth",
            "GitHub CLI isn't signed in.".into(),
            Some("Run `gh auth login` in a terminal, then try again."),
        );
    }
    fail(
        "github_failed",
        if raw.is_empty() {
            format!("Couldn't create `{owner}/{name}` on GitHub.")
        } else {
            raw.to_string()
        },
        None,
    )
}

pub fn remote_points_at(remote_url: &str, owner: &str, name: &str) -> bool {
    crate::gitops::remote_to_web_url(remote_url)
        .is_some_and(|web| web.eq_ignore_ascii_case(&format!("https://github.com/{owner}/{name}")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishPlan {
    Create,
    PushOnly { url: String },
    Conflict { origin: String },
}

// A retry after a failed push must push, not create: the repository already
// exists and `gh repo create` would only report the name as taken.
pub fn plan_publish(origin: Option<&str>, owner: &str, name: &str) -> PublishPlan {
    match origin {
        None => PublishPlan::Create,
        Some(url) if remote_points_at(url, owner, name) => PublishPlan::PushOnly {
            url: crate::gitops::remote_to_web_url(url)
                .unwrap_or_else(|| format!("https://github.com/{owner}/{name}")),
        },
        Some(url) => PublishPlan::Conflict {
            origin: url.to_string(),
        },
    }
}

pub fn classify_push_failure(stderr: &str) -> GithubFailure {
    let raw = stderr.trim();
    let low = raw.to_lowercase();
    if low.contains("authentication failed")
        || low.contains("could not read username")
        || low.contains("permission denied")
        || low.contains("403")
    {
        return GithubFailure {
            code: "push_auth",
            message: "Git couldn't authenticate with GitHub.".into(),
            remedy: Some(
                "Run `gh auth setup-git` (or check your SSH agent), then try again.".into(),
            ),
        };
    }
    if low.contains("could not resolve host") || low.contains("failed to connect") {
        return GithubFailure {
            code: "push_unreachable",
            message: "Couldn't reach GitHub to push.".into(),
            remedy: Some("Check your internet connection, then try again.".into()),
        };
    }
    // git 2.x no longer prints "non-fast-forward" in the common case; the
    // wording below is what it actually emits (verified against git 2.x).
    if low.contains("non-fast-forward")
        || low.contains("fetch first")
        || low.contains("updates were rejected")
        || low.contains("failed to push some refs")
    {
        return GithubFailure {
            code: "push_rejected",
            message: "The GitHub repository already has commits of its own.".into(),
            remedy: Some("Pull or rebase onto it in a terminal, or point this project at an empty repository.".into()),
        };
    }
    GithubFailure {
        code: "push_failed",
        message: if raw.is_empty() {
            "The push to GitHub failed.".into()
        } else {
            raw.to_string()
        },
        remedy: None,
    }
}

pub async fn create_github_repo(
    gh: &Path,
    repo: &Path,
    owner: &str,
    name: &str,
    private: bool,
    overlay: &[(String, String)],
) -> Result<String> {
    let repo_str = repo.to_str().ok_or_else(|| CoreError::OutputParse {
        program: "gh repo create".into(),
        detail: "repository path is not valid UTF-8".into(),
    })?;
    let slug = format!("{owner}/{name}");
    let out = Exec::new(gh)
        .args([
            "repo",
            "create",
            &slug,
            if private { "--private" } else { "--public" },
            "--source",
            repo_str,
            "--remote",
            "origin",
        ])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(300))
        .run()
        .await?;
    let url = out
        .stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("http"))
        .map(String::from)
        .unwrap_or_else(|| format!("https://github.com/{slug}"));
    Ok(url)
}

pub async fn push_upstream(
    git: &Path,
    repo: &Path,
    branch: &str,
    overlay: &[(String, String)],
) -> Result<()> {
    Exec::new(git)
        .arg("-C")
        .arg(repo)
        .args(["push", "-u", "origin", branch])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(300))
        .run()
        .await?;
    Ok(())
}

pub fn is_git_repo(path: &Path) -> bool {
    path.join(".git").exists()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RepoPathStatus {
    Missing,
    NonGit,
    Bare,
    Unborn,
    Ready,
}

pub fn classify_repo_path(path: &Path) -> RepoPathStatus {
    if !path.is_dir() {
        return RepoPathStatus::Missing;
    }
    let repo = match crate::gitops::open_repo(path) {
        Ok(repo) => repo,
        // A `.git` git2 can't open is still someone's history, never a folder
        // to init; `unreadable_repo` says why.
        Err(e) if is_git_repo(path) => {
            tracing::debug!("classifying as a repository anyway: {e}");
            return RepoPathStatus::Ready;
        }
        Err(_) => return RepoPathStatus::NonGit,
    };
    if repo.is_bare() {
        return RepoPathStatus::Bare;
    }
    let unborn = matches!(repo.head(), Err(e) if e.code() == git2::ErrorCode::UnbornBranch);
    if unborn {
        RepoPathStatus::Unborn
    } else {
        RepoPathStatus::Ready
    }
}

/// Why a path with a `.git` can't be opened: libgit2 lacks some repository
/// extensions (partial clones, reftable) and refuses other users' repos.
pub fn unreadable_repo(path: &Path) -> Option<CoreError> {
    if !is_git_repo(path) {
        return None;
    }
    let e = git2::Repository::open(path).err()?;
    Some(CoreError::RepoUnreadable {
        path: path.display().to_string(),
        detail: e.message().to_string(),
        not_owned: e.code() == git2::ErrorCode::Owner,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubRepo {
    pub name_with_owner: String,
    #[serde(default)]
    pub description: Option<String>,
    pub url: String,
    pub pushed_at: Option<String>,
    pub private: bool,
}

pub async fn github_repos(
    gh: &Path,
    limit: u32,
    overlay: &[(String, String)],
) -> Result<Vec<GithubRepo>> {
    // `gh repo list` omits organization-member repositories.
    let endpoint = format!("user/repos?per_page={}&sort=pushed", limit.min(100));
    let out = Exec::new(gh)
        .args(["api", &endpoint])
        .envs(overlay.iter().cloned())
        .timeout(Duration::from_secs(30))
        .run()
        .await?;

    #[derive(Deserialize)]
    struct ApiRepo {
        full_name: String,
        #[serde(default)]
        description: Option<String>,
        html_url: String,
        #[serde(default)]
        pushed_at: Option<String>,
        #[serde(default)]
        private: bool,
    }
    let raw: Vec<ApiRepo> =
        serde_json::from_str(&out.stdout).map_err(|e| CoreError::OutputParse {
            program: "gh api user/repos".into(),
            detail: e.to_string(),
        })?;
    Ok(raw
        .into_iter()
        .map(|r| GithubRepo {
            name_with_owner: r.full_name,
            description: r.description,
            url: r.html_url,
            pushed_at: r.pushed_at,
            private: r.private,
        })
        .collect())
}
