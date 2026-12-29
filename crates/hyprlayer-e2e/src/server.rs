use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use hyprlayer_proto::Features;
use hyprlayer_server::client::RpcClient;
use tokio::process::{Child, Command};

use crate::sandbox::Sandbox;

/// A cold start opens SQLite, runs migrations and probes every binary.
const STARTUP: Duration = Duration::from_secs(60);
const SHUTDOWN: Duration = Duration::from_secs(30);

/// A `hyprlayer-server serve` process on a sandbox's profile, killed on drop.
pub struct Server {
    child: Child,
    socket: PathBuf,
    stderr: PathBuf,
    opencode_pid: PathBuf,
    /// The connection that proved the server is listening. Kept, because a
    /// dropped `RpcClient` leaves its connection open until the server closes it.
    client: Option<Arc<RpcClient>>,
}

/// How a server ended.
pub struct Stopped {
    pub status: ExitStatus,
    pub still_listening: bool,
}

impl Server {
    pub async fn start(sandbox: &Sandbox) -> Self {
        Self::try_start(sandbox, "server-stderr")
            .await
            .unwrap_or_else(|said| panic!("hyprlayer-server exited before listening: {said}"))
    }

    // WHY: codex runs its hook command unquoted, so a server on a path with a space gives it none.
    pub async fn start_on_plain_path(sandbox: &Sandbox) -> Self {
        let plain = match binary().to_string_lossy().contains(char::is_whitespace) {
            true => {
                let name = binary().file_name().expect("the server's name");
                let copy = sandbox.root.join(name);
                hyprlayer_core::process::copy_executable(binary(), &copy).expect("copy the server");
                copy
            }
            false => binary().to_path_buf(),
        };
        Self::try_start_from(&plain, sandbox, "server-stderr")
            .await
            .unwrap_or_else(|said| panic!("hyprlayer-server exited before listening: {said}"))
    }

    pub async fn try_start(sandbox: &Sandbox, log: &str) -> Result<Self, String> {
        Self::try_start_from(binary(), sandbox, log).await
    }

    async fn try_start_from(bin: &Path, sandbox: &Sandbox, log: &str) -> Result<Self, String> {
        let stderr = sandbox.logs.join(format!("{log}.log"));
        let mut command = Command::new(bin);
        command
            .arg("serve")
            .env_clear()
            .envs(sandbox.server_env())
            .current_dir(&sandbox.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr).expect("create the stderr log"))
            .kill_on_drop(true);
        #[cfg(windows)]
        let child = sandbox_job::spawn_in(&sandbox.root, &mut command);
        #[cfg(not(windows))]
        let child = command.spawn().expect("spawn hyprlayer-server");
        child
            .id()
            .into_iter()
            .for_each(|pid| sandbox.ends_with_test(pid));
        let mut server = Self {
            child,
            socket: sandbox.socket(),
            stderr,
            opencode_pid: sandbox
                .app_data
                .join(hyprlayer_core::opencode::runtime::OPENCODE_PID_FILE),
            client: None,
        };
        server.wait_until_listening().await.map(|()| server)
    }

    async fn wait_until_listening(&mut self) -> Result<(), String> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("poll the server") {
                return Err(format!("({status}) {}", tail(&self.stderr)));
            }
            if let Ok(client) = RpcClient::connect_socket(&self.socket).await {
                self.client = Some(client);
                return Ok(());
            }
            assert!(
                started.elapsed() < STARTUP,
                "hyprlayer-server did not listen on {} within {STARTUP:?}",
                self.socket.display()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn pid(&self) -> u32 {
        self.child
            .id()
            .expect("a listening server has not been reaped")
    }

    /// The connection the server was first reached on.
    pub fn client(&self) -> Arc<RpcClient> {
        self.client
            .clone()
            .expect("a listening server has a client")
    }

    pub async fn connect_announcing(&self, features: Features) -> Arc<RpcClient> {
        let stream = hyprlayer_server::socket::connect(&self.socket)
            .await
            .expect("connect to hyprlayer-server");
        RpcClient::connect_announcing(stream, features)
            .await
            .expect("handshake with hyprlayer-server")
    }

    /// An additional, independent connection.
    pub async fn connect(&self) -> Arc<RpcClient> {
        RpcClient::connect_socket(&self.socket)
            .await
            .expect("connect to hyprlayer-server")
    }

    /// SIGKILL on Unix, `TerminateProcess` on Windows: the server writes nothing on its way out.
    pub async fn kill(&mut self) -> bool {
        self.child.start_kill().is_ok() && self.exited(Duration::from_secs(10)).await.is_some()
    }

    pub async fn crash(mut self) -> bool {
        let _ = self.child.start_kill();
        let exited = self.await_exit(Duration::from_secs(10));
        hyprlayer_core::process::orphan::reap_now(&self.opencode_pid);
        exited && RpcClient::connect_socket(&self.socket).await.is_err()
    }

    /// How the server ended, if it exits on its own within `within`.
    pub async fn exited(&mut self, within: Duration) -> Option<ExitStatus> {
        tokio::time::timeout(within, self.child.wait())
            .await
            .ok()
            .map(|status| status.expect("wait for hyprlayer-server"))
    }

    /// Stops the server the way `hyprlayer-server stop` does.
    pub async fn shutdown(mut self, client: &RpcClient) -> Stopped {
        client.request_shutdown().await.expect("request a shutdown");
        let status = tokio::time::timeout(SHUTDOWN, self.child.wait())
            .await
            .expect("hyprlayer-server exits after a shutdown request")
            .expect("wait for hyprlayer-server");
        let still_listening = RpcClient::connect_socket(&self.socket).await.is_ok();
        Stopped {
            status,
            still_listening,
        }
    }
}

/// `kill_on_drop` signals the server alone, and `opencode serve` runs in a process group of its
/// own, so a test that ends or panics without a shutdown would leave it behind. The rest of what
/// the server started is swept by `Sandbox`'s drop (`reap_sandbox`).
impl Drop for Server {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.report_exit();
        }
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        let _ = self.child.start_kill();
        let _ = self.await_exit(Duration::from_secs(10));
        hyprlayer_core::process::orphan::reap_now(&self.opencode_pid);
    }
}

impl Server {
    // WHY: a killed Windows process frees its SQLite locks before its `-shm` view, so a connection opened
    // before the exit lands fails SQLite's `-shm` truncate (SQLITE_IOERR_TRUNCATE).
    fn await_exit(&mut self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let exited = !matches!(self.child.try_wait(), Ok(None));
        if !exited {
            eprintln!("[e2e] hyprlayer-server did not exit within {within:?} of its kill");
        }
        exited
    }

    // WHY: a server that crashed shows a scenario only `server_disconnected`; its exit lands a
    // moment after its socket closes.
    fn report_exit(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(500);
        let status = std::iter::from_fn(|| {
            (Instant::now() < deadline).then(|| {
                let status = self.child.try_wait().ok().flatten();
                if status.is_none() {
                    std::thread::sleep(Duration::from_millis(50));
                }
                status
            })
        })
        .flatten()
        .next();
        if let Some(status) = status.filter(|s| !s.success()) {
            let log = self.stderr.display();
            match tail(&self.stderr) {
                t if t.is_empty() => {
                    eprintln!("[e2e] hyprlayer-server had exited ({status}); {log} is empty")
                }
                t => eprintln!(
                    "[e2e] hyprlayer-server had exited ({status}); the end of {log}:\n{t}"
                ),
            }
        }
    }
}

fn tail(log: &Path) -> String {
    const LINES: usize = 40;
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
}

/// Ends everything that names a sandbox root, and what runs under it: a harness (a codex
/// app-server, a claude stand-in) leads a process group of its own, so a server that was killed
/// or dropped leaves it behind. Panics when something survives the SIGKILL, so a scenario cannot
/// leave a process behind unnoticed.
pub(crate) fn reap_sandbox(roots: &[String], profiles: &[PathBuf]) {
    #[cfg(windows)]
    let ended = sandbox_job::end(roots);
    #[cfg(not(windows))]
    let ended = Vec::new();
    let left: Vec<_> = ended
        .into_iter()
        .chain(reap(roots, profiles, survivors(roots, profiles)))
        .collect();
    if !left.is_empty() && !std::thread::panicking() {
        panic!("the scenario left live processes after teardown: {left:?}");
    }
}

/// `(pid, command)` of every process whose command line names a sandbox root, plus the
/// descendants of those. This test process is never among them.
fn survivors(roots: &[String], profiles: &[PathBuf]) -> Vec<(u32, String)> {
    let table = process_table();
    let named = |command: &str| roots.iter().any(|root| command.contains(root.as_str()));
    // WHY: a killed server's runs are reparented and their command lines name no sandbox path.
    let marked: Vec<u32> = profiles
        .iter()
        .flat_map(|profile| hyprlayer_core::process::recorded_runs(profile))
        .map(|(pid, _)| pid)
        .collect();
    let mut found: Vec<u32> = table
        .iter()
        .filter(|(pid, _, command)| named(command) || marked.contains(pid))
        .map(|(pid, _, _)| *pid)
        .collect();
    let mut grown = true;
    while grown {
        grown = false;
        for (pid, parent, _) in &table {
            if found.contains(parent) && !found.contains(pid) {
                found.push(*pid);
                grown = true;
            }
        }
    }
    table
        .into_iter()
        .filter(|(pid, _, _)| found.contains(pid) && *pid != std::process::id())
        .map(|(pid, _, command)| (pid, command.chars().take(160).collect()))
        .collect()
}

#[cfg(unix)]
fn process_table() -> Vec<(u32, u32, String)> {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,ppid=,command="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let ppid = parts.next()?.parse().ok()?;
            Some((pid, ppid, parts.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

#[cfg(not(unix))]
fn process_table() -> Vec<(u32, u32, String)> {
    Vec::new()
}

/// SIGKILLs `doomed` (each one's group too, as the harnesses lead their own) and waits for
/// them to go; returns whoever is still alive.
#[cfg(unix)]
fn reap(roots: &[String], profiles: &[PathBuf], doomed: Vec<(u32, String)>) -> Vec<(u32, String)> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        for (pid, _) in &doomed {
            unsafe {
                libc::kill(-(*pid as i32), libc::SIGKILL);
                libc::kill(*pid as i32, libc::SIGKILL);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
        let alive: Vec<_> = survivors(roots, profiles)
            .into_iter()
            .chain(
                doomed
                    .iter()
                    .filter(|(pid, _)| {
                        hyprlayer_core::process::orphan::alive(*pid) && !is_zombie(*pid)
                    })
                    .cloned(),
            )
            .collect();
        if alive.is_empty() || Instant::now() > deadline {
            return alive;
        }
    }
}

#[cfg(not(unix))]
fn reap(_: &[String], _: &[PathBuf], _: Vec<(u32, String)>) -> Vec<(u32, String)> {
    Vec::new()
}

// windows: Windows has no process groups, and a child inherits the test's output handles, so an orphan
// of the server holds them past the test (nextest's LEAK). Every server of a sandbox runs in one
// kill-on-close job that forbids breakaway, ended when the sandbox drops.
#[cfg(windows)]
mod sandbox_job {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{LazyLock, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use hyprlayer_core::process::job::{JobObject, resume_process};
    use tokio::process::{Child, Command};

    static JOBS: LazyLock<Mutex<HashMap<PathBuf, JobObject>>> = LazyLock::new(Default::default);

    pub(super) fn spawn_in(root: &Path, command: &mut Command) -> Child {
        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        // WHY: held until it is in the job, so nothing the server starts at once escapes it.
        command.creation_flags(CREATE_SUSPENDED);
        let child = command.spawn().expect("spawn hyprlayer-server");
        let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
        let job = jobs
            .entry(root.to_path_buf())
            .or_insert_with(|| JobObject::kill_on_close().expect("create the sandbox's job"));
        job.adopt(&child)
            .expect("put hyprlayer-server in the sandbox's job");
        resume_process(child.id().expect("a spawned server has a pid"))
            .expect("resume hyprlayer-server");
        child
    }

    pub(super) fn end(roots: &[String]) -> Vec<(u32, String)> {
        let job = roots.iter().find_map(|root| {
            JOBS.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(Path::new(root.trim_end_matches('/')))
        });
        let Some(job) = job else {
            return Vec::new();
        };
        let leftover = job.members();
        if !leftover.is_empty() {
            eprintln!("ending what the scenario left running: {leftover:?}");
        }
        job.terminate();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !job.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        job.members()
    }
}

/// A killed child nobody has waited for still answers `kill(pid, 0)`.
#[cfg(unix)]
fn is_zombie(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim_start()
                .starts_with('Z')
        })
        .unwrap_or(true)
}

/// The binary every `Server` runs; agents reach it as `HYPRLAYER_CTL`.
pub fn server_binary() -> &'static Path {
    binary()
}

/// `HYPRLAYER_E2E_SERVER_BIN` when set (prebuilt, so parallel tests don't queue on
/// cargo's lock); else built from the current tree.
fn binary() -> &'static Path {
    static BINARY: LazyLock<PathBuf> = LazyLock::new(|| {
        if let Some(path) = std::env::var_os("HYPRLAYER_E2E_SERVER_BIN").map(PathBuf::from) {
            assert!(
                path.is_file(),
                "HYPRLAYER_E2E_SERVER_BIN={} is missing; run \
                 `cargo build --profile test -p hyprlayer-server` and point it at target/debug/hyprlayer-server, or unset it",
                path.display()
            );
            return path;
        }
        match std::env::var("NEXTEST_RUN_ID") {
            Ok(run) => run_copy(&run),
            Err(_) => build(),
        }
    });
    &BINARY
}

/// `hyprlayer-server` built from the current tree, in the running test's profile, at the path cargo
/// reports for it.
fn build() -> PathBuf {
    let (_, profile) = crate::journey::target_and_profile();
    let mut cargo = std::process::Command::new(env!("CARGO"));
    cargo.args([
        "build",
        "--quiet",
        "--message-format=json-render-diagnostics",
        "--package",
        "hyprlayer-server",
        "--bin",
        "hyprlayer-server",
    ]);
    match profile.file_name() == Some(OsStr::new("release")) {
        true => cargo.arg("--release"),
        false => cargo.args(["--profile", "test"]),
    };
    let out = cargo
        .stderr(Stdio::inherit())
        .output()
        .expect("run cargo build");
    assert!(out.status.success(), "building hyprlayer-server failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|msg| msg["target"]["name"] == "hyprlayer-server")
        .find_map(|msg| msg["executable"].as_str().map(PathBuf::from))
        .expect("cargo names the hyprlayer-server executable")
}

/// One build per nextest run, copied to a path no build writes: every cargo build,
/// even a no-op, re-links `target/<profile>/hyprlayer-server` while sibling tests spawn it.
fn run_copy(run: &str) -> PathBuf {
    let dir = crate::journey::target_dir().join("e2e").join("server");
    std::fs::create_dir_all(&dir).expect("create the server copy dir");
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))
        .expect("open the server copy lock");
    lock.lock().expect("lock the server copy");
    let copy = dir.join(format!("hyprlayer-server{}", std::env::consts::EXE_SUFFIX));
    let marker = dir.join("run");
    if std::fs::read_to_string(&marker).ok().as_deref() != Some(run) {
        let tmp = dir.join(".hyprlayer-server.tmp");
        hyprlayer_core::process::copy_executable(&build(), &tmp).expect("copy the server");
        // Renamed over, so a previous run's process still spawning it never finds it missing.
        std::fs::rename(&tmp, &copy).expect("publish the server copy");
        std::fs::write(&marker, run).expect("record the run");
    }
    copy
}
