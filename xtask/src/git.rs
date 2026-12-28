//! The repo's state, through the git binary.

use crate::cmd::Cmd;
use crate::version::{Version, version_line};
use anyhow::{Result, bail};
use std::collections::BTreeSet;
use std::path::Path;

pub type Stamps = std::collections::BTreeMap<String, Option<(std::time::SystemTime, u64)>>;

pub fn git(root: &Path) -> Cmd {
    Cmd::new("git").arg("-C").arg(root)
}

pub fn rev(root: &Path, rev: &str) -> Result<String> {
    git(root).args(["rev-parse", rev]).read()
}

/// The commit a ref names, or None when there is no such ref.
pub fn commit_of(root: &Path, name: &str) -> Option<String> {
    git(root)
        .args(["rev-parse", "-q", "--verify", &format!("{name}^{{commit}}")])
        .read()
        .ok()
}

pub fn head(root: &Path) -> Result<String> {
    rev(root, "HEAD")
}

pub fn short(root: &Path, rev: &str) -> String {
    git(root)
        .args(["rev-parse", "--short", rev])
        .read()
        .unwrap_or_else(|_| rev.chars().take(8).collect())
}

pub fn tree(root: &Path) -> Result<String> {
    rev(root, "HEAD^{tree}")
}

pub fn branch(root: &Path) -> Result<String> {
    git(root).args(["rev-parse", "--abbrev-ref", "HEAD"]).read()
}

/// `git status --porcelain` lines, less the paths in `except`.
pub fn dirty(root: &Path, except: &[&str]) -> Result<Vec<String>> {
    Ok(git(root)
        .args(["status", "--porcelain"])
        .read()?
        .lines()
        .filter(|line| !except.iter().any(|path| line.get(3..) == Some(*path)))
        .map(str::to_string)
        .collect())
}

pub fn stamps(root: &Path, except: &[&str]) -> Result<Stamps> {
    Ok(git(root)
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .read()?
        .split('\0')
        .filter(|f| !f.is_empty() && !except.contains(f))
        .map(|f| {
            let stamp =
                std::fs::symlink_metadata(root.join(f)).and_then(|m| Ok((m.modified()?, m.len())));
            (f.to_string(), stamp.ok())
        })
        .collect())
}

pub fn restamped(before: &Stamps, after: &Stamps) -> Vec<String> {
    before
        .keys()
        .chain(after.keys())
        .filter(|f| before.get(*f) != after.get(*f))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub fn tags(root: &Path, pattern: &str) -> Result<Vec<String>> {
    Ok(git(root)
        .args(["tag", "-l", pattern])
        .read()?
        .lines()
        .map(str::to_string)
        .collect())
}

/// The newest desktop version tagged v<version>.
pub fn newest_tag(root: &Path) -> Result<Version> {
    let tags = tags(root, "v*")?;
    Version::newest(tags.iter().filter_map(|t| t.strip_prefix('v')))
        .ok_or_else(|| anyhow::anyhow!("no v<version> tag in this repo"))
}

pub fn is_ancestor(root: &Path, ancestor: &str, of: &str) -> bool {
    git(root)
        .args(["merge-base", "--is-ancestor", ancestor, of])
        .status()
}

pub fn changed(root: &Path, from: &str, to: &str, paths: &[&str]) -> Result<Vec<String>> {
    Ok(git(root)
        .args(["diff", "--name-only", from, to, "--"])
        .args(paths)
        .read()?
        .lines()
        .map(str::to_string)
        .collect())
}

/// The files a release cut commits, which a gate run before the cut still vouches for.
pub const CUT_FILES: &[&str] = &[
    "changelog.json",
    "crates/hyprlayer-desktop/Cargo.toml",
    "Cargo.lock",
];

/// The paths whose change needs a new server version (ADR-0009).
pub const SERVER_PATHS: &[&str] = &[
    "crates/hyprlayer-server",
    "crates/hyprlayer-core",
    "crates/hyprlayer-models",
    "crates/hyprlayer-proto",
    "crates/ghostty-vt",
    "vendor/libghostty-vt",
    "vendor/portable-pty",
];

pub fn server_version(root: &Path) -> Result<String> {
    let text = std::fs::read_to_string(root.join("crates/hyprlayer-server/Cargo.toml"))?;
    version_line(&text)
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("no version line in crates/hyprlayer-server/Cargo.toml"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ServerState {
    /// Its version has no server-v tag: this release ships it.
    New,
    Unchanged,
}

/// The server's version rule: an x.y.z version, bumped whenever its code changed since its tag.
pub fn server_state(root: &Path) -> Result<ServerState> {
    let version = server_version(root)?;
    let parsed: Version = version.parse()?;
    if parsed.is_rc() {
        bail!(
            "crates/hyprlayer-server's version {version} is a release candidate: the server never takes one"
        );
    }
    let tag = format!("server-v{version}");
    if commit_of(root, &format!("refs/tags/{tag}")).is_none() {
        return Ok(ServerState::New);
    }
    if !changed(root, &tag, "HEAD", SERVER_PATHS)?.is_empty() {
        bail!(
            "server code changed since {tag}, but crates/hyprlayer-server is still {version}: bump it, and raise \
             MIN_SERVER_VERSION in crates/hyprlayer-client/src/server_version.rs if the app needs the change"
        );
    }
    Ok(ServerState::Unchanged)
}

// WHY: hyprlayer archives a worktree by moving it to `<repo>/archived-contexts/<same name>`. A clone lists only its own
// worktrees, so a name missing from this list proves nothing about another checkout.
pub fn archived_worktrees(root: &Path) -> BTreeSet<String> {
    let listed = match root.join(".git").exists() {
        true => git(root)
            .args(["worktree", "list", "--porcelain"])
            .read()
            .unwrap_or_default(),
        false => String::new(),
    };
    let paths: Vec<&Path> = listed
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(Path::new)
        .collect();
    let archive = paths.first().map(|main| main.join("archived-contexts"));
    let names = |archived: bool| -> BTreeSet<String> {
        paths
            .iter()
            .filter(|p| archive.as_ref().is_some_and(|dir| p.starts_with(dir)) == archived)
            .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .collect()
    };
    &names(true) - &names(false)
}
