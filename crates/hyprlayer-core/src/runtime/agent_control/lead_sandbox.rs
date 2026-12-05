//! The OS sandbox for code a Lead can write: `codex sandbox` writing only the roots it is given and
//! a scratch folder, with local sockets and this machine's ports out of reach.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;

use super::blocking;
use crate::process::Exec;

const PROFILE: &str = "hyprlayer-lead";
#[cfg(unix)]
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Prints `confined` only when a write outside the profile's roots fails; Git then reports on
/// stderr whether a local socket is out of reach too. Unix sockets lead to daemons that run
/// anything for their user (D-Bus, systemd, Docker).
#[cfg(unix)]
const PROBE: &str = r#"touch "$1" 2>/dev/null && exit 3
LC_ALL=C "$2" credential-cache --socket="$3" get </dev/null
printf confined"#;

/// Why no sandbox confines code a Lead wrote on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unconfined {
    NoCodex,
    Windows,
    /// The probe failed on Linux with no `bwrap` on the search path, which codex's Linux sandbox
    /// and a script's private `/tmp` run under.
    NoBubblewrap {
        detail: String,
    },
    /// `codex sandbox` ran but let the probe write outside its roots or reach a local socket.
    DoesNotConfine {
        detail: String,
    },
    /// The sandbox couldn't be set up: Git missing, a folder unwritable, not a worktree.
    Failed {
        detail: String,
    },
}

impl std::fmt::Display for Unconfined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoCodex => f.write_str("codex is not installed"),
            Self::Windows => f.write_str("there is none on Windows"),
            Self::NoBubblewrap { detail } => write!(
                f,
                "`codex sandbox` failed its check and bubblewrap (`bwrap`) is not installed: {detail}"
            ),
            Self::DoesNotConfine { detail } => {
                write!(f, "`codex sandbox` does not confine here: {detail}")
            }
            Self::Failed { detail } => f.write_str(detail),
        }
    }
}

impl Unconfined {
    /// What to do next, for an agent that wanted a script run.
    pub fn remedy(&self) -> String {
        let ask = "or ask the user to run the script";
        match self {
            Self::NoCodex => format!("Install codex on this machine so the script runs in its sandbox, {ask}."),
            Self::Windows => "Windows has no sandbox for a Lead's scripts; ask the user to run the script.".into(),
            Self::NoBubblewrap { .. } => format!("Install bubblewrap (`bwrap`) on this machine, {ask}."),
            Self::DoesNotConfine { .. } => format!(
                "codex's sandbox does not work on this machine; update codex or fix what the error names, {ask}."
            ),
            Self::Failed { .. } => format!("Fix what the error names, {ask}."),
        }
    }
}

/// What one sandbox may reach, as the server resolved it outside any sandbox.
pub(super) struct Reach {
    pub codex: Option<PathBuf>,
    pub git: PathBuf,
    pub search: OsString,
    /// codex's home: the profile, and nothing of the user's. Read-only inside the sandbox.
    pub home: PathBuf,
    /// Temp files and tool caches, writable and kept between runs.
    pub scratch: PathBuf,
    pub writable: Vec<PathBuf>,
    /// Paths under a writable root that stay read-only. Each must exist: on Linux a missing one
    /// shows up inside the sandbox as an empty file.
    pub read_only: Vec<PathBuf>,
}

/// Removes its codex home when dropped, so keep it while anything it started runs.
pub(crate) struct Sandbox {
    codex: PathBuf,
    search: OsString,
    home: PathBuf,
    scratch: PathBuf,
}

impl Sandbox {
    /// A sandbox proven to confine on this machine, or why there is none.
    pub(super) async fn open(reach: Reach) -> std::result::Result<Self, Unconfined> {
        let codex = reach.codex.clone().ok_or(Unconfined::NoCodex)?;
        let git = reach.git.clone();
        let sandbox = Self {
            codex,
            search: reach.search.clone(),
            home: reach.home.clone(),
            scratch: reach.scratch.clone(),
        };
        blocking(move || {
            std::fs::create_dir_all(reach.scratch.join("tmp"))?;
            std::fs::create_dir_all(reach.scratch.join("cache"))?;
            make_private_dir(&reach.scratch.join("run"))?;
            std::fs::create_dir_all(&reach.home)?;
            std::fs::write(reach.home.join("config.toml"), profile(&reach))?;
            Ok(())
        })
        .await
        .map_err(|e| Unconfined::Failed {
            detail: e.to_string(),
        })?;
        sandbox.probe(&git).await?;
        Ok(sandbox)
    }

    #[cfg(unix)]
    async fn probe(&self, git: &Path) -> std::result::Result<(), Unconfined> {
        let failed = |e: std::io::Error| Unconfined::Failed {
            detail: e.to_string(),
        };
        let canary = self.home.join("canary");
        // Short, as a socket's path must be.
        let socket = PathBuf::from(format!("/tmp/hl-probe-{}", uuid::Uuid::new_v4().simple()));
        let listener = std::os::unix::net::UnixListener::bind(&socket).map_err(failed)?;
        let ran = self
            .command(Path::new("sh"))
            .args(["-c", PROBE, "sh"])
            .arg(&canary)
            .arg(git)
            .arg(&socket)
            .timeout(PROBE_TIMEOUT)
            .run_unchecked()
            .await;
        drop(listener);
        let _ = std::fs::remove_file(&socket);
        let out = ran.map_err(|e| Unconfined::Failed {
            detail: e.to_string(),
        })?;
        let confined = out.exit_code == Some(0)
            && out.stdout == "confined"
            && out.stderr.contains("unable to connect to cache daemon")
            && !canary.exists();
        let detail = out.stderr.trim().to_string();
        match (confined, cfg!(target_os = "linux") && !self.finds("bwrap")) {
            (true, _) => Ok(()),
            (false, true) => Err(Unconfined::NoBubblewrap { detail }),
            (false, false) => Err(Unconfined::DoesNotConfine { detail }),
        }
    }

    #[cfg(not(unix))]
    async fn probe(&self, _git: &Path) -> std::result::Result<(), Unconfined> {
        Err(Unconfined::Windows)
    }

    #[cfg(unix)]
    fn finds(&self, program: &str) -> bool {
        std::env::split_paths(&self.search).any(|dir| dir.join(program).is_file())
    }

    pub fn codex(&self) -> &Path {
        &self.codex
    }

    /// codex's own working folder, so no project's `.codex` settings reach the profile.
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn cache(&self) -> PathBuf {
        self.scratch.join("cache")
    }

    /// Where tools keep sockets and locks; inside the scratch folder, so never the user's own.
    pub fn runtime_dir(&self) -> PathBuf {
        self.scratch.join("run")
    }

    pub fn env(&self) -> [(&'static str, OsString); 4] {
        [
            ("PATH", self.search.clone()),
            ("CODEX_HOME", self.home.clone().into()),
            ("TMPDIR", self.scratch.join("tmp").into()),
            ("XDG_CACHE_HOME", self.cache().into()),
        ]
    }

    /// codex's arguments up to and including `program`.
    pub fn args(&self, program: &Path) -> Vec<OsString> {
        // The managed proxy is what keeps local sockets and this machine's ports out of reach
        // while the network stays up for installs.
        ["sandbox", "--enable", "network_proxy", "-C"]
            .map(OsString::from)
            .into_iter()
            .chain([self.home.clone().into()])
            .chain(["-P", PROFILE, "--"].map(OsString::from))
            .chain([program.into()])
            .collect()
    }

    pub fn command(&self, program: &Path) -> Exec {
        Exec::new(&self.codex)
            .cwd(&self.home)
            .envs(self.env())
            .args(self.args(program))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// Owner-only from the start. One already there is left as it is: the scratch folder is writable
/// in the sandbox, so changing its mode could follow a link planted there.
fn make_private_dir(path: &Path) -> std::io::Result<()> {
    match owner_only().create(path) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn owner_only() -> std::fs::DirBuilder {
    let mut builder = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

#[cfg(not(unix))]
fn owner_only() -> std::fs::DirBuilder {
    std::fs::DirBuilder::new()
}

fn profile(reach: &Reach) -> String {
    let access = |path: &Path, access: &str| (path.to_string_lossy().into_owned(), access.into());
    let filesystem: toml::Table = std::iter::once((":root".to_string(), "read".into()))
        .chain(
            reach
                .writable
                .iter()
                .chain([&reach.scratch])
                .map(|path| access(path, "write")),
        )
        .chain(reach.read_only.iter().map(|path| access(path, "read")))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_reason_names_its_own_remedy() {
        let detail = || "x".to_string();
        let cases = [
            (Unconfined::NoCodex, "Install codex"),
            (Unconfined::Windows, "Windows has no sandbox"),
            (
                Unconfined::NoBubblewrap { detail: detail() },
                "Install bubblewrap",
            ),
            (
                Unconfined::DoesNotConfine { detail: detail() },
                "update codex",
            ),
            (
                Unconfined::Failed { detail: detail() },
                "Fix what the error names",
            ),
        ];
        for (why, remedy) in cases {
            let said = why.remedy();
            assert!(said.contains(remedy), "{why}: {said}");
            assert!(said.contains("ask the user"), "{why}: {said}");
            let codex = matches!(why, Unconfined::NoCodex | Unconfined::DoesNotConfine { .. });
            assert_eq!(said.contains("codex"), codex, "{why}: {said}");
        }
    }
}
