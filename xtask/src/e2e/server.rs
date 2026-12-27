use super::select::{changed, say};
use crate::cmd::Cmd;
use crate::config::{env, home};
use crate::sweep::Mode;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

const INPUTS: [&str; 11] = [
    "crates/hyprlayer-server",
    "crates/hyprlayer-core",
    "crates/hyprlayer-models",
    "crates/hyprlayer-proto",
    "crates/ghostty-vt",
    "Cargo.toml",
    "Cargo.lock",
    ".cargo",
    "rust-toolchain",
    "rust-toolchain.toml",
    "mise.toml",
];
const KEEP: usize = 3;
const BIN: &str = "hyprlayer-server";

pub fn cache() -> PathBuf {
    env("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache"))
        .join("hyprlayer-e2e")
}

fn executable(path: &Path) -> bool {
    path.is_file() && crate::config::mode(path).is_none_or(|m| m & 0o111 != 0)
}

fn touch(dir: &Path) {
    let _ = std::fs::File::open(dir).and_then(|f| f.set_modified(SystemTime::now()));
}

fn git(root: &Path) -> Cmd {
    Cmd::new("git").dir(root)
}

fn touches_server(root: &Path, base: &str) -> Result<bool> {
    Ok(changed(root, base)?.iter().any(|f| {
        INPUTS
            .iter()
            .any(|p| f == p || f.strip_prefix(p).is_some_and(|r| r.starts_with('/')))
    }))
}

#[derive(Debug)]
pub struct NoServer {
    bin: PathBuf,
    pub build_code: Option<i32>,
}

impl std::fmt::Display for NoServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no server at {}", self.bin.display())
    }
}

impl std::error::Error for NoServer {}

pub fn shared(root: &Path, base: &str) -> Result<Option<PathBuf>> {
    if let Some(bin) = env("HYPRLAYER_E2E_SERVER_BIN") {
        return Ok(Some(PathBuf::from(bin)));
    }
    if touches_server(root, base)? {
        say("branch changes the server; tests build their own");
        return Ok(None);
    }
    let key = git(root)
        .args(["rev-list", "-1", base, "--"])
        .args(INPUTS)
        .read()?;
    let dir = cache().join("server").join(&key);
    let bin = dir.join(BIN);
    if executable(&bin) {
        say(format!("server {key} reused"));
        touch(&dir);
        return Ok(Some(bin));
    }
    if crate::cmd::dry_run() {
        say(format!("would build server {key}"));
        return Ok(None);
    }
    std::fs::create_dir_all(cache().join("server"))?;
    let lock = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(cache().join("server/.lock"))?;
    if lock.try_lock().is_err() {
        say("waiting for another run's server build");
        lock.lock()?;
    }
    let built = build(root, &key);
    drop(lock);
    let build_code = match built {
        Ok(code) => code,
        Err(e) => {
            say(format!("{e:#}"));
            None
        }
    };
    match executable(&bin) {
        true => Ok(Some(bin)),
        false => Err(NoServer { bin, build_code }.into()),
    }
}

fn build(root: &Path, key: &str) -> Result<Option<i32>> {
    let (cache, start) = (cache(), Instant::now());
    let out = cache.join("server").join(key);
    if executable(&out.join(BIN)) {
        say(format!("server {key} reused (built while we waited)"));
        touch(&out);
        return Ok(None);
    }
    let src = cache.join("src");
    say(format!("building server {key} in {}", src.display()));
    let common = git(root)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .read()?;
    if !src.join(".git").is_dir() {
        git(root)
            .args(["clone", "-q", "--no-checkout", &common])
            .arg(&src)
            .read()?;
    }
    git(&src)
        .args([
            "fetch",
            "-q",
            &common,
            "+refs/remotes/origin/main:refs/remotes/origin/main",
        ])
        .read()?;
    git(&src)
        .args([
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "-q",
            "--force",
            "--detach",
            key,
        ])
        .read()?;
    let code = crate::prune::step(
        &Cmd::new("cargo")
            .args(["build", "-q", "-p", BIN, "--bin", BIN, "--manifest-path"])
            .arg(src.join("Cargo.toml"))
            .env("CARGO_TARGET_DIR", cache.join("target"))
            .dir(root)
            .forward_signals(),
    )?;
    crate::prune::after_dir(&cache.join("target"));
    if code != 0 {
        return Ok(Some(code));
    }
    std::fs::create_dir_all(&out)?;
    let tmp = out.join(format!(".{BIN}.tmp"));
    std::fs::copy(cache.join("target/debug").join(BIN), &tmp)?;
    std::fs::rename(&tmp, out.join(BIN))?;
    say(format!(
        "server {key} built in {}s",
        start.elapsed().as_secs()
    ));
    let mut built: Vec<(SystemTime, String)> = std::fs::read_dir(cache.join("server"))?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let hex =
                name.len() == 40 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            hex.then(|| Some((e.metadata().ok()?.modified().ok()?, name)))
                .flatten()
        })
        .collect();
    built.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mode = Mode::now().unwrap_or(Mode::Off);
    built.iter().skip(KEEP).try_for_each(|(_, d)| match mode {
        Mode::Off => Ok(()),
        Mode::List => {
            say(format!("would prune server {d}"));
            Ok(())
        }
        Mode::Remove => {
            say(format!("pruning server {d}"));
            std::fs::remove_dir_all(cache.join("server").join(d))
        }
    })?;
    Ok(None)
}
