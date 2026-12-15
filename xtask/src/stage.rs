//! `cargo xtask stage-server`: builds hyprlayer-server for one target and drops it where the client looks
//! before it downloads. The staging destination is the download cache, so the resolver has one lookup rather
//! than a dev branch and a real branch.
//!
//! It ships the working tree, not a commit: a staged binary exercises the server change in progress, and a
//! release is what has to be reproducible from a commit. `--from-head` is the reproducible mode. The Linux
//! server builds in the release's Linux builder container, sharing its warm volumes and its glibc floor. No
//! checksum is written: these bytes come from your own build, the same provenance the app itself has.

use crate::builders::{self, TempDir};
use crate::cmd::{Cmd, dry_run};
use crate::config::{env, home};
use crate::files;
use crate::git;
use crate::ui;
use crate::version::version_line;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub const LINUX_TRIPLE: &str = "x86_64-unknown-linux-gnu";
const MAC_TRIPLE: &str = "aarch64-apple-darwin";
const RELEASE_IDENTIFIER: &str = "ai.brightblock.hyprlayer";
/// The release install, then the debug build's default. The bytes are the same for both, so the default seeds
/// both: staging only to the release one put the binary in a cache the debug build never reads.
const IDENTIFIERS: [&str; 2] = [RELEASE_IDENTIFIER, "ai.brightblock.hyprlayer.dev"];
/// The dev install asks for its own commit's server, which this tree is not.
pub const DEV_IDENTIFIER: &str = "ai.brightblock.hyprlayer.main";

pub const HELP: &str = "\
cargo xtask stage-server [--triple <triple>] [--identifier <id> | --data-dir <dir>] [--version <v>] [--force] [--from-head]

  Builds hyprlayer-server and seeds the client's server cache with it.

  --triple <triple>     x86_64-unknown-linux-gnu (default) or aarch64-apple-darwin; a triple other than this
                        machine's builds in the Linux builder container (Docker)
  --identifier <id>     stage for one app identifier: ai.brightblock.hyprlayer (the release) or
                        ai.brightblock.hyprlayer.dev (the debug build's default). Default: both, but the release
                        only while server-v<version> is untagged. The dev install
                        (ai.brightblock.hyprlayer.main) stages its own: cargo xtask dev-install --remote <host>
  --data-dir <dir>      stage into this app data dir (absolute) instead of an identifier's
  --version <v>         key the cache at this version instead of the tree's hyprlayer-server version
  --force               rebuild even when the cache already holds it
  --from-head           build the committed HEAD instead of the working tree (container builds only)

HYPRLAYER_APP_DATA_DIR is not read; use --data-dir.";

pub struct Options {
    pub triple: String,
    pub identifier: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub version: Option<String>,
    pub force: bool,
    pub from_head: bool,
}

/// An app identifier's data dir on this machine.
pub fn data_dir_for(identifier: &str) -> Result<PathBuf> {
    match std::env::consts::OS {
        "macos" => Ok(home().join("Library/Application Support").join(identifier)),
        "linux" => Ok(env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".local/share"))
            .join(identifier)),
        os => bail!("unsupported client platform: {os} (pass --data-dir)"),
    }
}

pub fn host_triple() -> Result<String> {
    Cmd::new("rustc")
        .arg("-vV")
        .read()?
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_string))
        .context("could not read the host triple from `rustc -vV`")
}

fn check_target(opts: &Options) -> Result<()> {
    if opts.data_dir.is_some() && opts.identifier.is_some() {
        bail!("pass --data-dir or --identifier, not both");
    }
    if opts.data_dir.as_ref().is_some_and(|d| !d.is_absolute()) {
        bail!("--data-dir needs an absolute path");
    }
    let named_dev = opts.identifier.as_deref() == Some(DEV_IDENTIFIER)
        || opts
            .data_dir
            .as_ref()
            .and_then(|d| d.file_name())
            .is_some_and(|n| n == DEV_IDENTIFIER);
    if named_dev {
        bail!(
            "{DEV_IDENTIFIER} runs its own commit's server, not this tree's: use cargo xtask dev-install --remote <host>"
        );
    }
    // A shell may export the release dir for hand-run servers; any other value was meant as a target.
    match env("HYPRLAYER_APP_DATA_DIR") {
        Some(dir)
            if opts.data_dir.is_none()
                && opts.identifier.is_none()
                && Path::new(dir.trim_end_matches('/')) != data_dir_for(RELEASE_IDENTIFIER)? =>
        {
            bail!("HYPRLAYER_APP_DATA_DIR is not read here: pass --data-dir \"{dir}\"")
        }
        _ => Ok(()),
    }
}

/// The server's version, which the client keys its cache on (ADR-0009): HEAD's with --from-head.
fn server_version(root: &Path, from_head: bool) -> Result<String> {
    match from_head {
        true => {
            let toml = git::git(root)
                .args(["show", "HEAD:crates/hyprlayer-server/Cargo.toml"])
                .read()?;
            version_line(&toml)
                .map(str::to_string)
                .context("no version line in HEAD's crates/hyprlayer-server/Cargo.toml")
        }
        false => git::server_version(root),
    }
}

fn data_dirs(root: &Path, opts: &Options, version: &str) -> Result<Vec<PathBuf>> {
    if let Some(dir) = &opts.data_dir {
        return Ok(vec![dir.clone()]);
    }
    let identifiers: Vec<&str> = match &opts.identifier {
        Some(id) => vec![id.as_str()],
        None if git::commit_of(root, &format!("refs/tags/server-v{version}")).is_some() => {
            // The release app prefers its cache to the download.
            ui::say(format!(
                "skipping the release cache: server-v{version} is released, so a staged build would shadow it \
                 (pass --identifier {RELEASE_IDENTIFIER} to stage there)"
            ));
            IDENTIFIERS[1..].to_vec()
        }
        None => IDENTIFIERS.to_vec(),
    };
    identifiers.into_iter().map(data_dir_for).collect()
}

pub fn run(root: &Path, opts: &Options) -> Result<()> {
    check_target(opts)?;
    let host = host_triple()?;
    let local = match opts.triple.as_str() {
        t if t == host => true,
        LINUX_TRIPLE => false,
        MAC_TRIPLE => bail!(
            "no builder for {MAC_TRIPLE} on a {host} client: build it on an Apple silicon Mac"
        ),
        t => bail!("no builder for {t}: {LINUX_TRIPLE} or {MAC_TRIPLE}"),
    };
    if opts.from_head && local {
        bail!(
            "--from-head needs the container build; {} on this {host} machine builds the working tree with local cargo",
            opts.triple
        );
    }
    let version = server_version(root, opts.from_head)?;
    let cache_version = opts.version.clone().unwrap_or_else(|| version.clone());
    let caches: Vec<PathBuf> = data_dirs(root, opts, &cache_version)?
        .into_iter()
        .map(|d| {
            d.join("server-cache")
                .join(&cache_version)
                .join(format!("hyprlayer-server-{}", opts.triple))
        })
        .collect();
    let list = |caches: &[PathBuf]| {
        caches
            .iter()
            .map(|c| format!("\n    {}", c.display()))
            .collect::<String>()
    };
    if !opts.force && caches.iter().all(|c| c.is_file()) {
        ui::ok(format!(
            "already staged in {} cache(s):{}",
            caches.len(),
            list(&caches)
        ));
        return Ok(());
    }

    let tmp = TempDir::new("stage")?;
    let built = match local {
        true => build_local(root, &version, &opts.triple)?,
        false => build_in_container(root, &version, opts.from_head, &tmp.0)?,
    };
    if dry_run() {
        println!(
            "  \x1b[2mwould stage {} into:{}\x1b[0m",
            built.display(),
            list(&caches)
        );
        return Ok(());
    }
    caches
        .iter()
        .try_for_each(|cache| install_executable(&built, cache))?;
    ui::ok(format!(
        "staged hyprlayer-server {version} ({}, sha256 {}) into {} cache(s):{}",
        opts.triple,
        files::sha256(&built)?,
        caches.len(),
        list(&caches)
    ));
    Ok(())
}

/// Copies `from` to `to` as an executable, through a rename, so a running copy is never written into.
pub fn install_executable(from: &Path, to: &Path) -> Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", to.display()));
    std::fs::copy(from, &tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, to).with_context(|| format!("cannot replace {}", to.display()))
}

fn build_local(root: &Path, version: &str, triple: &str) -> Result<PathBuf> {
    ui::say(format!(
        "building hyprlayer-server {version} for {triple} locally"
    ));
    crate::zig::setup(root)?;
    Cmd::new("cargo")
        .args(["build", "--release", "-p", "hyprlayer-server"])
        .dir(root)
        .run()?;
    let bin = env("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"))
        .join("release/hyprlayer-server");
    if !dry_run() && !bin.is_file() {
        bail!("expected binary not found: {}", bin.display());
    }
    Ok(bin)
}

fn build_in_container(root: &Path, version: &str, from_head: bool, tmp: &Path) -> Result<PathBuf> {
    let tarball = tmp.join("hyprlayer-src.tgz");
    let tree = match from_head {
        true => {
            ui::say("archiving HEAD");
            "HEAD".to_string()
        }
        false => {
            ui::say("archiving the working tree");
            working_tree(root, tmp)?
        }
    };
    git::git(root)
        .args(["archive", "--format=tar.gz", "-o"])
        .arg(&tarball)
        .arg(&tree)
        .run_always()?;
    ui::say(format!(
        "building hyprlayer-server {version} for {LINUX_TRIPLE} in the Linux builder container"
    ));
    let out = tmp.join("out");
    let built = builders::linux_server(root, &tarball, &out)?;
    if !dry_run() && built != version {
        bail!("the container built hyprlayer-server {built} but the cache is keyed {version}");
    }
    Ok(out.join(format!("hyprlayer-server-{LINUX_TRIPLE}")))
}

/// The tree `git add -A` would commit, through a scratch index so the real one is untouched.
fn working_tree(root: &Path, tmp: &Path) -> Result<String> {
    let index = tmp.join("index");
    let real = git::git(root)
        .args(["rev-parse", "--path-format=absolute", "--git-path", "index"])
        .read()?;
    std::fs::copy(&real, &index).with_context(|| format!("cannot copy {real}"))?;
    git::git(root)
        .args(["add", "-A"])
        .env("GIT_INDEX_FILE", &index)
        .run_always()?;
    git::git(root)
        .arg("write-tree")
        .env("GIT_INDEX_FILE", &index)
        .read()
}
