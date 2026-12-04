//! The OS sandbox a Lead's mediated commit runs in. Hooks and filters take their commands from the
//! worktree, which the Lead writes, so Git runs under `codex sandbox` against a private copy of the
//! repository, with the real `.git` read-only. Afterwards the server itself publishes the new
//! objects, the Lead's branch and the index.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::lead_worktrees::config_entries;
use super::{blocking, denied};
use crate::error::{CoreError, Result};
use crate::process::Exec;

const PROFILE: &str = "hyprlayer-commit";
#[cfg(unix)]
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Prints `confined` only when a write outside the profile's roots fails; Git then reports on
/// stderr whether a local socket is out of reach too. Unix sockets lead to daemons that run
/// anything for their user (D-Bus, systemd, Docker).
#[cfg(unix)]
const PROBE: &str = r#"touch "$1" 2>/dev/null && exit 3
LC_ALL=C "$2" credential-cache --socket="$3" get </dev/null
printf confined"#;

/// A Lead's linked worktree, as the server resolved it outside any sandbox.
#[derive(Clone)]
pub(super) struct Worktree {
    pub git: PathBuf,
    pub search: OsString,
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub common: PathBuf,
    pub branch: String,
}

impl Worktree {
    pub fn branch_ref(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }

    /// `git` in this worktree, named outright so a rewritten `.git` file can't point it elsewhere.
    pub fn git(&self) -> Exec {
        Exec::new(&self.git)
            .cwd(&self.root)
            .env("PATH", &self.search)
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.root)
    }

    /// Holds the index the way `git commit` does, for as long as the guard lives.
    pub fn lock_index(&self) -> Result<IndexLock> {
        let path = self.git_dir.join("index.lock");
        std::fs::File::create_new(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => self.busy(),
            _ => CoreError::Io(e),
        })?;
        Ok(IndexLock { path })
    }

    pub fn busy(&self) -> CoreError {
        CoreError::LeadCommitBusy {
            path: self.root.display().to_string(),
        }
    }
}

pub(super) struct IndexLock {
    path: PathBuf,
}

impl IndexLock {
    fn replace_index(mut self, with: &Path) -> Result<()> {
        copy_file(with, &self.path)?;
        std::fs::rename(&self.path, self.path.with_file_name("index"))?;
        // Renamed away: a lock found there now is someone else's.
        self.path = PathBuf::new();
        Ok(())
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The folders of one worktree's sandbox. Only `repo` and `scratch` are writable inside it.
#[derive(Clone)]
struct Folders {
    /// codex's home: the profile, and nothing of the user's.
    home: PathBuf,
    /// The private repository Git commits into. Each commit gets a new path, so nothing an
    /// earlier sandbox left running can write it.
    repo: PathBuf,
    /// Temp files and hook-manager caches, kept between commits.
    scratch: PathBuf,
    /// The server's own working files.
    staging: PathBuf,
}

impl Folders {
    fn create(base: &Path) -> Result<Self> {
        std::fs::create_dir_all(base)?;
        let base = dunce::canonicalize(base)?;
        let fresh = |name: &str| {
            let dir = base.join(name);
            match std::fs::remove_dir_all(&dir) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            std::fs::create_dir_all(&dir).map(|()| dir)
        };
        let scratch = base.join("scratch");
        std::fs::create_dir_all(scratch.join("tmp"))?;
        std::fs::create_dir_all(scratch.join("cache"))?;
        let repo = fresh("repo")?.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&repo)?;
        Ok(Self {
            home: fresh("home")?,
            repo,
            staging: fresh("staging")?,
            scratch,
        })
    }
}

pub(super) struct CommitSandbox {
    codex: PathBuf,
    worktree: Worktree,
    folders: Folders,
}

impl CommitSandbox {
    /// A sandbox proven to confine on this machine, or why there is none.
    pub async fn open(
        codex: Option<PathBuf>,
        base: PathBuf,
        worktree: &Worktree,
    ) -> std::result::Result<Self, String> {
        let codex = codex.ok_or("codex is not installed")?;
        if worktree.common.join("reftable").exists() {
            return Err("it does not support reftable repositories".into());
        }
        let writable = worktree.root.clone();
        let folders = blocking(move || {
            let folders = Folders::create(&base)?;
            std::fs::write(
                folders.home.join("config.toml"),
                profile(&writable, &folders),
            )?;
            Ok(folders)
        })
        .await
        .map_err(|e| e.to_string())?;
        let sandbox = Self {
            codex,
            worktree: worktree.clone(),
            folders,
        };
        sandbox.probe().await?;
        Ok(sandbox)
    }

    #[cfg(unix)]
    async fn probe(&self) -> std::result::Result<(), String> {
        let canary = self.folders.home.join("canary");
        // Short, as a socket's path must be.
        let socket = PathBuf::from(format!("/tmp/hl-probe-{}", uuid::Uuid::new_v4().simple()));
        let listener =
            std::os::unix::net::UnixListener::bind(&socket).map_err(|e| e.to_string())?;
        let ran = self
            .command(Path::new("sh"))
            .args(["-c", PROBE, "sh"])
            .arg(&canary)
            .arg(&self.worktree.git)
            .arg(&socket)
            .timeout(PROBE_TIMEOUT)
            .run_unchecked()
            .await;
        drop(listener);
        let _ = std::fs::remove_file(&socket);
        let out = ran.map_err(|e| e.to_string())?;
        let confined = out.exit_code == Some(0)
            && out.stdout == "confined"
            && out.stderr.contains("unable to connect to cache daemon")
            && !canary.exists();
        match confined {
            true => Ok(()),
            false => Err(format!(
                "`codex sandbox` does not confine here: {}",
                out.stderr.trim()
            )),
        }
    }

    #[cfg(not(unix))]
    async fn probe(&self) -> std::result::Result<(), String> {
        Err("there is none on Windows".into())
    }

    fn command(&self, program: &Path) -> Exec {
        let folders = &self.folders;
        Exec::new(&self.codex)
            .cwd(&folders.home)
            .env("PATH", &self.worktree.search)
            .env("CODEX_HOME", &folders.home)
            .env("TMPDIR", folders.scratch.join("tmp"))
            .env("XDG_CACHE_HOME", folders.scratch.join("cache"))
            // The managed proxy is what keeps local sockets and this machine's ports out of
            // reach while the network stays up for hook managers' installs.
            .args(["sandbox", "--enable", "network_proxy", "-C"])
            .arg(&folders.home)
            .args(["-P", PROFILE, "--"])
            .arg(program)
    }

    /// `git` inside the sandbox, committing into the private repository.
    pub fn git(&self) -> Exec {
        self.command(&self.worktree.git)
            .arg("-C")
            .arg(&self.worktree.root)
            .arg("--git-dir")
            .arg(&self.folders.repo)
            .arg("--work-tree")
            .arg(&self.worktree.root)
    }

    /// Fills the private repository from the real one. `config` is `git config --show-origin
    /// --null --list` there.
    pub async fn mirror(&self, config: &str) -> Result<()> {
        let format = self
            .worktree
            .git()
            .args(["rev-parse", "--show-object-format"])
            .run()
            .await?;
        let config = private_config(config, format.stdout.trim());
        let (from, to) = (self.worktree.clone(), self.folders.repo.clone());
        blocking(move || {
            if ["MERGE_HEAD", "CHERRY_PICK_HEAD"]
                .iter()
                .any(|head| from.git_dir.join(head).exists())
            {
                return Err(denied("finish the merge or cherry-pick in progress first"));
            }
            std::fs::write(to.join("config"), config)?;
            std::fs::write(to.join("HEAD"), format!("ref: {}\n", from.branch_ref()))?;
            std::fs::create_dir_all(to.join("objects/info"))?;
            std::fs::write(
                to.join("objects/info/alternates"),
                format!("{}\n", from.common.join("objects").display()),
            )?;
            std::fs::create_dir_all(to.join("refs/heads"))?;
            for shared in ["refs", "packed-refs", "shallow", "info"] {
                copy_missing(&from.common.join(shared), &to.join(shared))?;
            }
            copy_missing(&from.git_dir.join("index"), &to.join("index"))
        })
        .await
    }

    /// Brings the private commit into the real repository: objects re-hashed by Git, then the
    /// index and the branch, with no hooks run.
    pub async fn publish(
        &self,
        old: &str,
        subject: &str,
        config_hooks: &[String],
        lock: IndexLock,
    ) -> Result<()> {
        let Folders { repo, staging, .. } = self.folders.clone();
        let branch = self.worktree.branch_ref();
        let tip_file = repo.join(&branch);
        let tip = blocking(move || Ok(std::fs::read_to_string(tip_file).unwrap_or_default()))
            .await?
            .trim()
            .to_string();
        if tip == old || tip.len() != old.len() || !tip.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(denied("the commit did not move your branch"));
        }
        let off: Vec<String> = [
            "core.hooksPath=/dev/null".into(),
            "core.fsmonitor=false".into(),
        ]
        .into_iter()
        .chain(
            config_hooks
                .iter()
                .map(|name| format!("hook.{name}.enabled=false")),
        )
        .flat_map(|pair| ["-c".to_string(), pair])
        .collect();
        let git = || self.worktree.git().args(&off).arg("--literal-pathspecs");
        let pack = git()
            .args(["pack-objects", "--revs", "--quiet"])
            .arg(staging.join("pack"))
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", repo.join("objects"))
            .stdin(format!("{tip}\n^{old}\n"))
            .run()
            .await?;
        let pack = staging.join(format!("pack-{}.pack", pack.stdout.trim()));
        let pack = blocking(move || Ok(std::fs::read(pack)?)).await?;
        git()
            .args(["unpack-objects", "-q", "--strict"])
            .stdin(pack)
            .run()
            .await?;
        let parent = git()
            .args(["rev-parse", "--verify"])
            .arg(format!("{tip}^"))
            .run()
            .await?;
        if parent.stdout.trim() != old {
            return Err(denied("the commit does not sit on your branch's tip"));
        }
        let (private, shared) = (repo.join("lfs/objects"), self.worktree.common.clone());
        let (from, index) = (self.worktree.git_dir.join("index"), staging.join("index"));
        let copy = index.clone();
        blocking(move || {
            copy_lfs_objects(&private, &shared.join("lfs/objects"))?;
            copy_missing(&from, &copy)
        })
        .await?;
        let changed = git()
            .args(["diff-tree", "-r", "-z", "--no-renames", "--name-only"])
            .args([old, &tip])
            .run()
            .await?
            .stdout;
        // An empty pathspec file would reset the whole index.
        if !changed.is_empty() {
            git()
                .args(["reset", "--quiet", "--no-refresh", &tip])
                .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
                .env("GIT_INDEX_FILE", &index)
                .stdin(changed)
                .run()
                .await?;
        }
        git()
            .args(["update-ref", "-m", &format!("commit: {subject}")])
            .args([&branch, &tip, old])
            .run()
            .await?;
        blocking(move || lock.replace_index(&index)).await
    }
}

fn profile(worktree: &Path, folders: &Folders) -> String {
    let access = |path: &Path, access: &str| (path.to_string_lossy().into_owned(), access.into());
    let filesystem: toml::Table = [
        (":root".to_string(), "read".into()),
        access(worktree, "write"),
        access(&worktree.join(".git"), "read"),
        access(&folders.repo, "write"),
        access(&folders.scratch, "write"),
    ]
    .into_iter()
    .collect();
    let domains: toml::Table = [("*".to_string(), "allow".into())].into_iter().collect();
    let network: toml::Table = [
        ("enabled".to_string(), true.into()),
        ("domains".to_string(), domains.into()),
    ]
    .into_iter()
    .collect();
    let rules: toml::Table = [
        ("filesystem".to_string(), filesystem.into()),
        ("network".to_string(), network.into()),
    ]
    .into_iter()
    .collect();
    let named: toml::Table = [(PROFILE.to_string(), rules.into())].into_iter().collect();
    toml::Table::from_iter([("permissions".to_string(), named.into())]).to_string()
}

/// The real worktree's configuration, written out entry by entry: a `includeIf "gitdir:…"`
/// would stop matching in the private folder. `config.worktree` is left behind, as a Lead commit
/// never honours it.
fn private_config(listing: &str, object_format: &str) -> String {
    let format = match object_format {
        "sha256" => "\trepositoryformatversion = 1\n[extensions]\n\tobjectformat = sha256\n",
        _ => "\trepositoryformatversion = 0\n",
    };
    let entries: String = config_entries(listing)
        .filter(|(origin, key, _)| {
            origin.starts_with("file:")
                && !origin.ends_with("config.worktree")
                && ![
                    "include.",
                    "includeif.",
                    "extensions.",
                    "core.repositoryformatversion",
                ]
                .iter()
                .any(|prefix| key.starts_with(prefix))
                && *key != "core.worktree"
        })
        .filter_map(|(_, key, value)| config_line(key, value))
        .collect();
    format!("[core]\n{format}{entries}[core]\n\tbare = false\n")
}

fn config_line(key: &str, value: Option<&str>) -> Option<String> {
    let (section, rest) = key.split_once('.')?;
    let (subsection, name) = match rest.rsplit_once('.') {
        Some((subsection, name)) => (format!(" {}", quoted(subsection)), name),
        None => (String::new(), rest),
    };
    let value = value.map_or_else(String::new, |value| format!(" = {}", quoted(value)));
    Some(format!("[{section}{subsection}]\n\t{name}{value}\n"))
}

fn quoted(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

/// Copies the files of `from` that `to` lacks. Symlinks are skipped, so nothing a sandboxed
/// process planted is followed.
fn copy_missing(from: &Path, to: &Path) -> Result<()> {
    let Ok(meta) = std::fs::symlink_metadata(from) else {
        return Ok(());
    };
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let name = entry?.file_name();
            copy_missing(&from.join(&name), &to.join(&name))?;
        }
    } else if meta.is_file() && !to.exists() {
        copy_file(from, to)?;
    }
    Ok(())
}

/// Brings over the LFS objects a sandboxed clean filter stored, keeping only those whose bytes
/// hash to their name and place.
fn copy_lfs_objects(from: &Path, to: &Path) -> Result<()> {
    let entries = |dir: &Path| -> Result<Vec<String>> {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => std::fs::read_dir(dir)?
                .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
                .collect(),
            _ => Ok(Vec::new()),
        }
    };
    for first in entries(from)? {
        for second in entries(&from.join(&first))? {
            let folder = Path::new(&first).join(&second);
            for oid in entries(&from.join(&folder))? {
                let source = from.join(&folder).join(&oid);
                let named = oid.len() == 64 && oid.starts_with(&format!("{first}{second}"));
                if named && std::fs::symlink_metadata(&source)?.is_file() {
                    copy_verified(&source, &to.join(&folder), &oid)?;
                }
            }
        }
    }
    Ok(())
}

/// Hashes the copy rather than the source, which could still change.
fn copy_verified(source: &Path, folder: &Path, sha256: &str) -> Result<()> {
    let target = folder.join(sha256);
    if target.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(folder)?;
    let partial = folder.join(format!("{sha256}.partial"));
    std::fs::copy(source, &partial)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut std::fs::File::open(&partial)?, &mut hasher)?;
    match format!("{:x}", hasher.finalize()) == sha256 {
        true => std::fs::rename(&partial, target)?,
        false => std::fs::remove_file(&partial)?,
    }
    Ok(())
}

/// Keeps the modification time: Git compares an index's against its entries to spot racy edits.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::copy(from, to)?;
    let modified = std::fs::metadata(from)?.modified()?;
    std::fs::File::options()
        .write(true)
        .open(to)?
        .set_modified(modified)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lfs_objects_that_hash_to_their_name_are_published() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("private"), dir.path().join("shared"));
        let good = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let forged = format!("2cf2{}", "0".repeat(60));
        let folder = from.join("2c/f2");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(good), "hello").unwrap();
        std::fs::write(folder.join(&forged), "poison").unwrap();
        std::fs::write(folder.join("planted"), "x").unwrap();
        std::fs::write(from.join("planted"), "x").unwrap();

        copy_lfs_objects(&from, &to).unwrap();

        let kept: Vec<_> = std::fs::read_dir(to.join("2c/f2"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(kept, [good]);
        assert!(!to.join("planted").exists());
    }

    #[test]
    fn the_private_config_repeats_every_file_entry_but_the_worktrees_own() {
        let listing = "file:/u/.gitconfig\0includeif.gitdir:~/w/.path\nw\0file:/u/w\0user.name\nA \"B\"\0file:/r/.git/config\0remote.a.b.url\nx\\y\0file:/r/.git/config\0core.bare\0file:/r/.git/worktrees/w/config.worktree\0filter.x.clean\ncat\0command line:\0a.b\nc\0";

        let config = private_config(listing, "sha1");

        assert_eq!(
            config,
            "[core]\n\trepositoryformatversion = 0\n[user]\n\tname = \"A \\\"B\\\"\"\n[remote \"a.b\"]\n\turl = \"x\\\\y\"\n[core]\n\tbare\n[core]\n\tbare = false\n"
        );
    }
}
