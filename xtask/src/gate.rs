//! The release gate and its record: one file per commit that passed, or that a release candidate was cut
//! without, under the release cache. A cut reuses a pass; publish requires one.
//!
//! The gate (`here`) is format and clippy for the GPUI client's crates, one cargo nextest run of hyprlayer-e2e's
//! local and container tiers (the only tests the repo keeps), the packaged build, and the GPUI E2E tier: a desktop
//! release also publishes the server. Tauri stays out. On macOS it runs on the Linux test host: xtask syncs the
//! tree there and runs `cargo xtask gate --here` over ssh.

use crate::cmd::{dry_run, Cmd};
use crate::config::{env, Config};
use crate::files;
use crate::git::{self, CUT_FILES};
use crate::ui;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GateState {
    Pass,
    Ungated,
    None,
}

fn record_file(config: &Config, sha: &str) -> PathBuf {
    config.cache.join("gate").join(sha)
}

pub fn state(config: &Config, sha: &str) -> GateState {
    match files::read(&record_file(config, sha))
        .as_deref()
        .and_then(|t| t.split_whitespace().next())
    {
        Some("pass") => GateState::Pass,
        Some("ungated") => GateState::Ungated,
        _ => GateState::None,
    }
}

pub fn record(config: &Config, sha: &str, state: GateState) -> Result<()> {
    let word = match state {
        GateState::Pass => "pass",
        GateState::Ungated => "ungated",
        GateState::None => return Ok(()),
    };
    if dry_run() {
        println!("  \x1b[2mwould record the gate as {word} for {sha}\x1b[0m");
        return Ok(());
    }
    let host = Cmd::new("hostname").read().unwrap_or_default();
    files::write(
        &record_file(config, sha),
        &format!("{word} {} {host}\n", files::utc_now()),
    )
}

/// The state of the commit a release was gated on: the tagged commit, or its parent when the cut committed
/// only the version and the changelog.
pub fn state_for_release(config: &Config, sha: &str) -> GateState {
    let root = &config.root;
    match state(config, sha) {
        GateState::None => git::rev(root, &format!("{sha}^"))
            .ok()
            .filter(|parent| {
                git::git(root)
                    .args(["diff", "--name-only", parent, sha])
                    .read()
                    .is_ok_and(|names| names.lines().all(|n| CUT_FILES.contains(&n)))
            })
            .map(|parent| state(config, &parent))
            .unwrap_or(GateState::None),
        s => s,
    }
}

/// Where the gate runs: macOS sends it to the Linux test host, unless GATE_HOST=local.
pub fn remote() -> bool {
    cfg!(target_os = "macos") && env("GATE_HOST").as_deref() != Some("local")
}

/// Runs the gate on HEAD and records a pass, unless HEAD passed already (and not `force`).
pub fn run(config: &Config, force: bool) -> Result<()> {
    let root = &config.root;
    if !git::dirty(root, &["changelog.json"])?.is_empty() {
        bail!("the working tree has changes besides changelog.json: the gate's record names a commit, so commit them first");
    }
    let sha = git::head(root)?;
    if !force && state(config, &sha) == GateState::Pass {
        ui::ok(format!(
            "the gate passed on {} already; --force runs it again",
            git::short(root, &sha)
        ));
        return Ok(());
    }
    crate::lint::run(root)?;
    if remote() {
        let host = TestHost::from_env()?;
        ui::say(format!(
            "gate on the Linux test host {} (GATE_HOST=local runs it here)",
            host.host
        ));
        // Before the sync, which would rewrite the tree under a gate already running from this checkout.
        host.probe(root)?;
        let (host, tree) = host.sync(root)?;
        host.run_in(&tree, "cargo xtask gate --here")?;
    } else {
        here(root)?;
    }
    // HEAD again: a gate that ran while someone committed would otherwise vouch for the wrong commit.
    if git::head(root)? != sha {
        bail!("HEAD moved while the gate ran: run it again");
    }
    record(config, &sha, GateState::Pass)
}

/// The ignored tests the gate runs: the container tier and the desktop's ssh sign-in. A change to either list
/// must reach scripts/gate-tests.sh, Tauri's copy, too.
const EXPECTED_IGNORED: &[&str] = &[
    "hyprlayer-e2e::pr_lifecycle pr_lifecycle",
    "hyprlayer-e2e::remote_host remote_host",
    "hyprlayer-e2e::remote_login_shell a_fish_login_shell_runs_every_remote_script",
    "hyprlayer-e2e::remote_slow_start remote_slow_start",
    "hyprlayer-e2e::server_memory remote_server_memory",
    "hyprlayer-e2e::ssh_sign_in ssh_sign_in",
];

/// The real-CLI driver smokes (scripts/smoke.sh) and Linux's screen baseline stay out; nextest can't filter on
/// #[ignore]. The GPUI scenarios run on their own after the server's.
const GATE_FILTER: &str = "not (binary_id(hyprlayer-e2e::claude_driver_smoke) | binary_id(hyprlayer-e2e::codex_driver_smoke) | binary_id(hyprlayer-e2e::opencode_driver_smoke) | (binary_id(hyprlayer-e2e::shared_terminal_screen) & test(=baseline::shared_terminal_screen_baseline)))";

/// One timed step.
fn step(cmd: Cmd) -> Result<()> {
    let what = cmd.display();
    let start = Instant::now();
    cmd.run()?;
    println!("  ⏱ {what}: {}s", start.elapsed().as_secs());
    Ok(())
}

/// `<binary-id> <test>` for each test `cargo nextest list` matches with `args`, sorted.
fn matching(root: &Path, args: &[&str]) -> Result<Vec<String>> {
    let mut tests: Vec<String> = Cmd::new("cargo")
        .args(["nextest", "list", "-p", "hyprlayer-e2e"])
        .args(args)
        .args(["--message-format", "oneline"])
        .dir(root)
        .read()?
        .lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect();
    tests.sort();
    Ok(tests)
}

/// The cargo-nextest version .config/nextest.toml requires, as `0.9.145`.
fn nextest_floor(root: &Path) -> Result<String> {
    std::fs::read_to_string(root.join(".config/nextest.toml"))?
        .lines()
        .find_map(|l| {
            l.strip_prefix("nextest-version = { required = \"")
                .and_then(|r| r.strip_suffix("\" }"))
                .map(str::to_string)
        })
        .context(".config/nextest.toml has no nextest-version")
}

fn version_parts(v: &str) -> Vec<u64> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// Runs the gate in this tree, holding the host's gate lock. A dry run takes no lock and writes no holder, so it
/// never stands in a running gate's way or names itself in its lock file.
pub fn here(root: &Path) -> Result<()> {
    let _lock = match dry_run() {
        true => {
            if !GateLock::free()? {
                ui::warn(
                    "another release gate is running on this host: a real run would stop here",
                );
            }
            println!(
                "  \x1b[2mwould take the release-gate lock {}\x1b[0m",
                lock_path().display()
            );
            None
        }
        false => Some(GateLock::take()?),
    };
    crate::zig::setup(root)?;
    let cargo = |args: &[&str]| Cmd::new("cargo").args(args).dir(root);
    // The container E2E tier reaches a Linux host over real ssh, the path remote users take: Docker is checked
    // before the long steps rather than after.
    if !Cmd::new("docker").arg("info").timeout(30).status() {
        bail!("Docker is not running: the E2E container tier needs it. Start Docker and re-run");
    }
    // Checked here because nextest's own floor only bites after the server build.
    let floor = nextest_floor(root)?;
    let have = Cmd::new("cargo")
        .args(["nextest", "--version"])
        .read()
        .ok()
        .and_then(|v| {
            v.lines()
                .next()?
                .strip_prefix("cargo-nextest ")?
                .split_whitespace()
                .next()
                .map(str::to_string)
        });
    if !have
        .as_deref()
        .is_some_and(|h| version_parts(h) >= version_parts(&floor))
    {
        bail!(
            "the gate runs tests with cargo-nextest {floor}+ (found: {}): brew install cargo-nextest, or cargo install --locked cargo-nextest",
            have.as_deref().unwrap_or("none")
        );
    }

    // Every check and tier runs whatever the others did, so one attempt shows every failure: only the builds
    // the tiers need stop it.
    let checks = [
        cargo(&["fmt", "--all", "--check"]),
        cargo(&[
            "clippy",
            "-p",
            "hyprlayer-client",
            "-p",
            "hyprlayer-ui",
            "-p",
            "hyprlayer-desktop",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ]),
    ];
    let failed_checks = failures(checks);
    // Copied out of target/debug: the test build relinks that one with the workspace's features. The GPUI tier
    // runs against this copy too. Absolute: the E2E tests run the server from their sandboxes.
    step(cargo(&["build", "-p", "hyprlayer-server"]))?;
    let target = std::path::absolute(
        env("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target")),
    )?;
    let server = target.join("gate/hyprlayer-server");
    if !dry_run() {
        std::fs::create_dir_all(target.join("gate"))?;
        let tmp = target.join("gate/hyprlayer-server.tmp");
        std::fs::copy(target.join("debug/hyprlayer-server"), &tmp)?;
        std::fs::rename(&tmp, &server)?;
    }
    // --no-fail-fast whatever the profile: a tier stopped at its first failure hides the rest until the next run.
    let nextest = |extra: &[&str]| {
        cargo(&["nextest", "run", "-p", "hyprlayer-e2e", "--no-fail-fast"])
            .args(extra)
            .env("HYPRLAYER_E2E_SERVER_BIN", &server)
    };
    let gate = [
        "--profile",
        "gate",
        "--run-ignored",
        "all",
        "-E",
        GATE_FILTER,
    ];
    step(nextest(&[&gate[..], &["--no-run"]].concat()))?;
    if !dry_run() {
        let ignored = matching(root, &["--run-ignored", "only", "-E", GATE_FILTER])?;
        if ignored != EXPECTED_IGNORED {
            bail!(
                "the gate filter admits a different set of ignored tests:\n{}\nupdate GATE_FILTER or EXPECTED_IGNORED in xtask/src/gate.rs",
                ignored.join("\n")
            );
        }
        // It excludes whole binaries, so a test added to one without #[ignore] would silently skip the gate.
        let dropped = matching(root, &["-E", &format!("not ({GATE_FILTER})")])?;
        if !dropped.is_empty() {
            bail!(
                "the gate filter drops tests that aren't ignored:\n{}\nnarrow GATE_FILTER in xtask/src/gate.rs",
                dropped.join("\n")
            );
        }
    }
    let tiers = [
        nextest(&gate),
        // Specta-less: the app enables it, embedders don't.
        cargo(&[
            "check",
            "-p",
            "hyprlayer-models",
            "-p",
            "hyprlayer-core",
            "-p",
            "hyprlayer-proto",
        ]),
        cargo(&["check", "-p", "hyprlayer-desktop", "--features", "packaged"]),
        nextest(&[
            "--features",
            "gpui",
            "-E",
            "binary_id(hyprlayer-e2e::gpui_*)",
        ]),
    ];
    let failed: Vec<String> = failed_checks.into_iter().chain(failures(tiers)).collect();
    if !failed.is_empty() {
        bail!(
            "{} gate step(s) failed (each one's failing tests are listed in its summary above):\n  {}",
            failed.len(),
            failed.join("\n  ")
        );
    }
    Ok(())
}

/// Runs every one of `steps`, and names those that failed.
fn failures(steps: impl IntoIterator<Item = Cmd>) -> Vec<String> {
    steps
        .into_iter()
        .filter_map(|cmd| {
            let what = cmd.display();
            step(cmd).err().map(|e| {
                ui::fail(format!("{e:#}"));
                what
            })
        })
        .collect()
}

/// One release gate per host: two at once share the host's Docker, caches and binaries, and one's build can
/// rewrite a binary the other is running. The same flock(2) on the same file as scripts/gate-lock.pl, which
/// Tauri's release takes, so the two exclude each other. Released when this drops or the process ends.
struct GateLock(#[allow(dead_code)] std::fs::File);

fn lock_path() -> PathBuf {
    env("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::config::home().join(".cache"))
        .join("hyprlayer-release-gate.lock")
}

impl GateLock {
    #[cfg(unix)]
    fn take() -> Result<Self> {
        use std::io::{Read, Seek, Write};
        use std::os::fd::AsRawFd;
        let path = lock_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        // SAFETY: flock(2) on a descriptor this File owns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let mut holder = String::new();
            let _ = file.rewind().and_then(|_| file.read_to_string(&mut holder));
            let holder = holder.trim();
            ui::fail(format!(
                "another release gate is running on this host{}. Wait for it to finish, then re-run. Lock: {}",
                if holder.is_empty() { String::new() } else { format!(" ({holder})") },
                path.display()
            ));
            // gate-lock.pl's code for a held lock.
            std::process::exit(75);
        }
        file.set_len(0)?;
        let cwd = std::env::current_dir().unwrap_or_default();
        writeln!(
            file,
            "pid {}, since {}, in {}",
            std::process::id(),
            files::utc_now(),
            cwd.display()
        )?;
        Ok(Self(file))
    }

    #[cfg(not(unix))]
    fn take() -> Result<Self> {
        bail!("the gate runs on Linux or macOS")
    }

    /// Whether another process holds it, without taking it.
    pub fn free() -> Result<bool> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let path = lock_path();
            let Ok(file) = std::fs::OpenOptions::new().read(true).open(&path) else {
                return Ok(true);
            };
            // SAFETY: flock(2) on a descriptor this File owns; closing it releases the lock.
            Ok(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0)
        }
        #[cfg(not(unix))]
        Ok(true)
    }
}

/// Whether this host's gate lock is free.
pub fn local_free() -> Result<bool> {
    GateLock::free()
}

/// The Linux test host (HL_LINUX_HOST, HL_LINUX_USER in hosts.env), where the gate runs from macOS.
pub struct TestHost {
    pub host: String,
    dest: String,
    /// The synced tree, relative to the host's home: one per checkout, since cargo trusts mtimes and a
    /// shared target would reuse other branches' builds. The same one scripts/remote-host.sh uses.
    tree: String,
}

impl TestHost {
    pub fn from_env() -> Result<Self> {
        let need = |var: &str| {
            env(var).with_context(|| {
                format!("{var} is unset: set it in ~/.config/hyprlayer-dev/hosts.env (see scripts/hosts.env.example) or the environment")
            })
        };
        let (host, user) = (need("HL_LINUX_HOST")?, need("HL_LINUX_USER")?);
        Ok(Self {
            dest: format!("{user}@{host}"),
            host,
            tree: String::new(),
        })
    }

    fn with_tree(mut self, root: &Path) -> Self {
        self.tree = format!(
            "hl-src/{}",
            root.file_name().unwrap_or_default().to_string_lossy()
        );
        self
    }

    /// ssh options: the host's key pinned outside ~/.ssh, as scripts/remote-host-ssh does.
    fn ssh_options(shared: bool) -> Vec<String> {
        let cache = crate::config::home().join(".cache/hyprlayer");
        let _ = std::fs::create_dir_all(&cache);
        let mut opts = vec![
            "-p".into(),
            "22".into(),
            "-o".into(),
            format!(
                "UserKnownHostsFile={}",
                cache.join("linux-test-host-known-hosts").display()
            ),
            "-o".into(),
            "StrictHostKeyChecking=accept-new".into(),
            "-o".into(),
            "BatchMode=yes".into(),
        ];
        // A long step gets its own connection with keepalives: a shared master's come from whichever ssh opened it,
        // and a proxy with an idle timeout drops the session while rustc works silently for minutes.
        let rest: [String; 6] = match shared {
            true => [
                "-o".into(),
                "ControlMaster=auto".into(),
                "-o".into(),
                "ControlPersist=10m".into(),
                "-o".into(),
                format!("ControlPath={}", cache.join("linux-test-host-%C").display()),
            ],
            false => [
                "-o".into(),
                "ControlPath=none".into(),
                "-o".into(),
                "ServerAliveInterval=30".into(),
                "-o".into(),
                "ServerAliveCountMax=6".into(),
            ],
        };
        opts.extend(rest);
        opts
    }

    fn ssh(&self, shared: bool) -> Cmd {
        Cmd::new("ssh")
            .args(Self::ssh_options(shared))
            .arg(&self.dest)
    }

    /// Fails unless the host's gate lock is free. Syncs nothing. gate-lock.pl's probe runs there from argv, and
    /// only its own answer passes: an empty program, from a payload that never arrived, would exit 0 too.
    pub fn probe(&self, root: &Path) -> Result<()> {
        let script = base64_of(&std::fs::read_to_string(root.join("scripts/gate-lock.pl"))?);
        let answer = self
            .ssh(true)
            .arg(format!("perl -e \"$(echo {script} | base64 -d)\" probe"))
            .timeout(30)
            .read();
        match answer {
            Ok(a) if a.trim() == "gate-lock: free" => Ok(()),
            Ok(a) => bail!("the test host did not report its release-gate lock free: {a}"),
            Err(e) => bail!("the test host did not report its release-gate lock free: {e:#}"),
        }
    }

    /// Copies git's tracked and unignored files (plus dist/, which src-tauri's frontendDist needs) to the host,
    /// then prunes the rest there but what the host builds (scripts/remote-host-prune.py). rsync, not a bind
    /// mount: an ignored dir can hold tens of GB. The prune replaces --delete, which macOS's openrsync skips
    /// under --files-from. Returns the tree's absolute path on the host.
    pub fn sync(self, root: &Path) -> Result<(Self, String)> {
        let me = self.with_tree(root);
        let listed = Cmd::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "-co", "--exclude-standard", "-z"])
            .read()?;
        let dist = walk(&root.join("dist"), root);
        let list: Vec<String> = listed
            .split('\0')
            .map(str::to_string)
            .chain(dist)
            .filter(|f| !f.is_empty())
            .filter(|f| std::fs::symlink_metadata(root.join(f)).is_ok())
            .collect();
        let nul_list = list.iter().fold(String::new(), |acc, f| acc + f + "\0");
        let list_file = std::env::temp_dir().join(format!("hyprlayer-sync-{}", std::process::id()));
        files::write(&list_file, &nul_list)?;
        let _removes = {
            let list_file = list_file.clone();
            crate::cleanup::on_exit(format!("{} is removed", list_file.display()), move || {
                let _ = std::fs::remove_file(&list_file);
            })
        };
        // A dry run only looks: it makes no tree there.
        let home = me
            .ssh(true)
            .arg(if dry_run() {
                String::from("pwd")
            } else {
                format!("mkdir -p {} && pwd", me.tree)
            })
            .timeout(60)
            .read()?;
        let shell_ssh = std::iter::once("ssh".to_string())
            .chain(Self::ssh_options(true))
            .collect::<Vec<_>>()
            .join(" ");
        Cmd::new("rsync")
            .args(["-a", "-0"])
            .arg(format!("--files-from={}", list_file.display()))
            .args(["-e", &shell_ssh])
            .arg(format!("{}/", root.display()))
            .arg(format!("{}:{}/", me.dest, me.tree))
            .run()?;
        let prune = base64_of(&std::fs::read_to_string(
            root.join("scripts/remote-host-prune.py"),
        )?);
        me.ssh(true)
            .arg(format!(
                "python3 -c \"$(echo {prune} | base64 -d)\" {}",
                me.tree
            ))
            .stdin(nul_list)
            .run_quiet()?;
        let at = format!("{}/{}", home.trim(), me.tree);
        Ok((me, at))
    }

    /// Runs `command` in the synced tree on a connection of its own, with cargo and mise.toml's Zig on PATH by
    /// the synced scripts/zig.sh's hl_toolchain, which finds them when the session's PATH has no mise, and
    /// fails naming what it could not find. Under bash whatever the login shell: base64 passes any shell intact.
    pub fn run_in(&self, tree: &str, command: &str) -> Result<()> {
        let script = format!(
            "cd '{tree}' || exit 1\n. scripts/zig.sh && hl_toolchain \"$PWD\" || exit 1\n{command}\n"
        );
        self.ssh(false)
            .arg(format!(
                "bash -c \"$(echo {} | base64 -d)\"",
                base64_of(&script)
            ))
            .run()
    }
}

fn base64_of(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text)
}

/// Every file under `dir`, relative to `root`.
fn walk(dir: &Path, root: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .flat_map(|e| {
                    let path = e.path();
                    match e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        true => walk(&path, root),
                        false => vec![path
                            .strip_prefix(root)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .into_owned()],
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}
