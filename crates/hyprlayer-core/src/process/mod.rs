pub mod appimage;
pub mod binaries;
mod executable;
pub mod exit;
mod finish;
mod holds;
#[cfg(windows)]
pub mod job;
pub mod login_shell;
pub mod orphan;
mod sessions;
pub(crate) mod version;
pub(crate) use sessions::Identity;

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

use crate::error::{CoreError, Result};

pub use executable::{copy_executable, write_executable};
pub(crate) use finish::stop_watch;
pub use finish::{begin_stop, end_runs, finish_runs};
pub use holds::{RepoTurn, repo_holds, repo_turn};
use sessions::{Fate, RunRecord};
pub use sessions::{record_runs, recorded_runs};

pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// WHY: double-quoted, bash turns `\\server` into `\server`; MSYS runs `C:/…` and `//server/share/…`.
pub(crate) fn msys_program(path: &str) -> String {
    path.replace('\\', "/")
}

// WHY: claude runs hooks and the statusLine through Git Bash on Windows, and `sh` elsewhere.
pub(crate) fn sh_quoted_ctl(ctl: &Path) -> String {
    let ctl = ctl.to_string_lossy();
    if cfg!(windows) {
        sh_quote(&msys_program(&ctl))
    } else {
        sh_quote(&ctl)
    }
}

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const BOUNDED_READ_CHUNK: usize = 8 * 1024;
const BOUNDED_DRAIN: Duration = Duration::from_millis(500);
const BOUNDED_REAP: Duration = Duration::from_secs(2);
#[cfg(unix)]
const TERM_GRACE: Duration = Duration::from_secs(2);
#[cfg(unix)]
const EXIT_POLL: Duration = Duration::from_millis(50);
const LOCK_POLL: Duration = Duration::from_millis(250);
const WRITE_RECHECK: Duration = Duration::from_millis(250);
const STDERR_TAIL_CHARS: usize = 2000;
/// Longer arguments are prompts or file bodies; the log gets their length.
const LOGGED_ARG_CHARS: usize = 200;
const LOGGED_STDERR_BYTES: usize = 500;

pub struct Exec {
    program: PathBuf,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    env: Vec<(OsString, OsString)>,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    stop_window: Option<Duration>,
    exclusive: Option<PathBuf>,
    holding: Vec<Arc<dyn RunHold>>,
    repo: Option<PathBuf>,
    writing: Option<Writing>,
    fate: Fate,
    stderr_discarded: bool,
    ends_with_child: bool,
}

type Writing = Arc<dyn Fn() -> bool + Send + Sync>;

// WHY: a hold the caller took outlives its request with the run, and learns the child it guards.
pub trait RunHold: Send + Sync {
    fn spawned(&self, _pid: u32) {}
}

#[derive(Debug)]
pub struct ExecOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
}

impl Exec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            stdin: None,
            timeout: DEFAULT_TIMEOUT,
            stop_window: Some(finish::STOP_WINDOW),
            exclusive: None,
            holding: Vec::new(),
            repo: None,
            writing: None,
            fate: Fate::Ends,
            stderr_discarded: false,
            ends_with_child: false,
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Bulk form of `env`, for merging a caller-resolved set (e.g. the
    /// per-attach overlay, ADR-0009 §7) over whatever this builder already has.
    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        self.env
            .extend(vars.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(data.into());
        self
    }

    // WHY: an install or a Setup script a stop cut short leaves its work half done, so it keeps its
    // whole timeout past a stop instead of the window other runs get.
    pub fn finishes_on_stop(mut self) -> Self {
        self.stop_window = None;
        self
    }

    // WHY: a run a stopped server is still finishing holds `lock` from its process, so the next
    // server's run of the same install waits for it instead of starting a second one.
    pub fn exclusive(mut self, lock: impl Into<PathBuf>) -> Self {
        self.exclusive = Some(lock.into());
        self
    }

    // WHY: a lock the caller took keeps holding for the run's life, past a stop that drops the caller.
    pub fn holding(mut self, lock: Arc<dyn RunHold>) -> Self {
        self.holding.push(lock);
        self
    }

    // WHY: the next server may serve while a stopped one still writes `repo`, so a run here waits for
    // every older server's runs in it before it starts.
    pub fn in_repo(mut self, repo: impl Into<PathBuf>) -> Self {
        self.repo = Some(repo.into());
        self
    }

    // WHY: a stop's window cuts a run that is only waiting on a network, but not while `writing` says
    // it is mid-write: it is cut once that ends, or at its own timeout.
    pub fn writing_while(mut self, writing: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.writing = Some(Arc::new(writing));
        self
    }

    // WHY: a run's output is read to EOF, and a helper the program leaves running can hold stderr
    // open long after it exits.
    pub fn discard_stderr(mut self) -> Self {
        self.stderr_discarded = true;
        self
    }

    pub fn ends_with_child(mut self) -> Self {
        self.ends_with_child = true;
        self
    }

    // WHY: the next sync waits for a sync a killed server left (`hyprlayer-sync.pid`), so the next
    // server's sweep leaves it running instead of cutting it mid-rebase.
    pub fn kept_past_server(mut self) -> Self {
        self.fate = Fate::Kept;
        self
    }

    // WHY: a probe talks over stdin and stdout, and dropping it mid-exchange must end what its
    // harness started, not the harness alone.
    pub fn spawn_interactive(&self) -> Result<Interactive> {
        let mut child = self.spawn_child(Mode::Interactive)?;
        let group = GroupGuard::new(&child, self.fate)?;
        Ok(Interactive {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            group,
            child,
        })
    }

    pub(crate) fn timeout_duration(&self) -> Duration {
        self.timeout
    }

    pub(crate) fn check_status(&self, output: ExecOutput) -> Result<ExecOutput> {
        if output.exit_code == Some(0) {
            Ok(output)
        } else {
            Err(CoreError::Exec {
                program: program_name(&self.program_display()),
                exit: output.exit_code,
                stderr_tail: tail(&output.stderr, STDERR_TAIL_CHARS),
            })
        }
    }

    pub async fn run(self) -> Result<ExecOutput> {
        let output = self.run_unchecked().await?;
        self.check_status(output)
    }

    pub async fn run_unchecked(&self) -> Result<ExecOutput> {
        let started = Instant::now();
        let ran = self.spawn_and_wait().await;
        let elapsed = started.elapsed();
        match &ran {
            Ok(out) if out.exit_code == Some(0) => {
                tracing::debug!("`{}` succeeded in {elapsed:?}", self.describe());
            }
            Ok(out) => tracing::debug!(
                "`{}` exited {:?} in {elapsed:?}: {}",
                self.describe(),
                out.exit_code,
                crate::redact::url_credentials(crate::redact::tail(
                    out.stderr.trim(),
                    LOGGED_STDERR_BYTES
                ))
            ),
            Err(CoreError::ExecTimeout { seconds, .. }) => {
                tracing::warn!(
                    "`{}` timed out after {seconds}s and was killed",
                    self.describe()
                );
            }
            Err(e) => tracing::debug!("`{}` could not run: {e}", self.describe()),
        }
        ran
    }

    /// stdout and stderr share one ring of `ring_bytes`; a timeout or cancel keeps what was read.
    pub async fn run_bounded(&self, ring_bytes: usize, cancel: &Notify) -> Result<BoundedOutput> {
        // Enabled before the spawn, so a cancel signalled earlier starts nothing and a later one is never missed.
        let cancelled = cancel.notified();
        tokio::pin!(cancelled);
        if cancelled.as_mut().enable() {
            return Ok(BoundedOutput {
                tail: String::new(),
                exit_code: None,
                timed_out: false,
                cancelled: true,
            });
        }

        let mut child = self.spawn_child(Mode::Unfed)?;
        let mut group = GroupGuard::new(&child, self.fate)?;
        group.whole_session = self.ends_with_child;
        let mut pipes = Pipes::new(&mut child, ring_bytes);
        let deadline = tokio::time::sleep(self.timeout);
        tokio::pin!(deadline);
        let leader = child.id();
        let unreaped = cfg!(unix) && self.ends_with_child;

        let ended = loop {
            tokio::select! {
                _ = pipes.pump(), if pipes.open() => {}
                () = left_unreaped(leader), if unreaped => break Ended::Left,
                status = child.wait(), if !unreaped => break Ended::Exited(status),
                _ = &mut deadline => break Ended::TimedOut,
                _ = &mut cancelled => break Ended::Cancelled,
            }
        };
        if self.ends_with_child {
            group.end_tree().await;
        }
        let timed_out = matches!(ended, Ended::TimedOut);
        let was_cancelled = matches!(ended, Ended::Cancelled);
        let status = match ended {
            Ended::Exited(status) => Some(status.map_err(CoreError::Io)?),
            Ended::Left => Some(child.wait().await.map_err(CoreError::Io)?),
            Ended::TimedOut | Ended::Cancelled => {
                group.kill();
                let _ = child.start_kill();
                tokio::time::timeout(BOUNDED_REAP, child.wait())
                    .await
                    .ok()
                    .and_then(|reaped| reaped.ok())
            }
        };
        // Reaped: the pid may be reused from here, so the guard must not fire on it.
        group.disarm();
        // A process that outlived the child can hold the pipes open, so the drain is bounded.
        let _ = tokio::time::timeout(BOUNDED_DRAIN, async { while pipes.pump().await {} }).await;

        if timed_out {
            tracing::warn!(
                "`{}` timed out after {}s and was killed",
                self.describe(),
                self.timeout.as_secs()
            );
        }
        Ok(BoundedOutput {
            tail: pipes.ring.into_tail(),
            exit_code: status.and_then(|status| status.code()),
            timed_out,
            cancelled: was_cancelled,
        })
    }

    /// Program, cwd and arguments for a log line, with credentials in URLs,
    /// values after key- or token-like flags, and long arguments masked.
    fn describe(&self) -> String {
        let mut out = program_name(&self.program_display());
        let mut secret_next = false;
        for arg in &self.args {
            let arg = arg.to_string_lossy();
            out.push(' ');
            let flag = arg.starts_with('-');
            let lower = arg.to_ascii_lowercase();
            let names_secret = ["key", "token", "secret", "password"]
                .iter()
                .any(|word| lower.contains(word));
            if secret_next && !flag {
                out.push_str("<redacted>");
            } else if let (true, true, Some((name, _))) = (flag, names_secret, arg.split_once('='))
            {
                out.push_str(name);
                out.push_str("=<redacted>");
            } else if arg.chars().count() > LOGGED_ARG_CHARS {
                out.push_str(&format!("<{} chars>", arg.chars().count()));
            } else {
                out.push_str(&crate::redact::url_credentials(&arg));
            }
            secret_next = flag && names_secret && !arg.contains('=');
        }
        if let Some(cwd) = &self.cwd {
            out.push_str(&format!(" (in {})", cwd.display()));
        }
        out
    }

    // WHY: every run leads its own session (a job on Windows), which dies with it on a timeout or a
    // dropped future: `kill_on_drop` reaches the child alone, so a `git` under `hyprlayer` outlived it.
    // A session, not a group: an interactive login shell in a background group stops on SIGTTIN.
    fn spawn_child(&self, mode: Mode) -> Result<tokio::process::Child> {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(&self.args)
            .stdin(match mode {
                Mode::Interactive | Mode::Fed => Stdio::piped(),
                Mode::Unfed => Stdio::null(),
            })
            .stdout(Stdio::piped())
            .stderr(match (mode, self.stderr_discarded) {
                (Mode::Interactive, _) | (_, true) => Stdio::null(),
                (Mode::Fed | Mode::Unfed, false) => Stdio::piped(),
            })
            .kill_on_drop(true);

        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        appimage::scrub_tokio(&mut cmd);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const CREATE_SUSPENDED: u32 = 0x0000_0004;
            // WHY: held until `GroupGuard` has put it in its job, so nothing it starts escapes.
            cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        }

        #[cfg(unix)]
        // SAFETY: setsid is async-signal-safe and touches no parent state.
        unsafe {
            cmd.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }

        cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::BinaryMissing {
                    name: program_name(&self.program_display()),
                }
            } else {
                CoreError::Io(e)
            }
        })
    }

    async fn spawn_and_wait(&self) -> Result<ExecOutput> {
        let held = match &self.exclusive {
            Some(lock) => Some(self.wait_for_lock(lock).await?),
            None => None,
        };
        let repo = self.repo.as_deref().and_then(holds::hold);
        if let Some(repo) = &repo {
            holds::outwait_older(repo, &self.describe()).await;
        }
        let started = Instant::now();
        let mut child = self.spawn_child(match self.stdin {
            Some(_) => Mode::Fed,
            None => Mode::Unfed,
        })?;
        let group = GroupGuard::new(&child, self.fate)?;
        if let Some(pid) = child.id() {
            for hold in &self.holding {
                hold.spawned(pid);
            }
        }
        let cancel = Arc::new(Notify::new());
        let run = Run {
            program: program_name(&self.program_display()),
            stdout: child.stdout.take().expect("stdout piped"),
            stderr: child.stderr.take(),
            stdin: child.stdin.take().zip(self.stdin.clone()),
            child,
            group,
            deadline: tokio::time::Instant::from_std(started + self.timeout),
            window: self.stop_window,
            writing: self.writing.clone(),
            cancel: cancel.clone(),
            ends_with_child: self.ends_with_child,
            _held: held,
            _holding: self.holding.clone(),
            _repo: repo,
            _live: finish::Live::new(),
        };
        let mut caller = CancelOnDrop(Some(cancel));
        let ended = tokio::spawn(run.drive()).await;
        caller.0 = None;
        match ended.map_err(|e| CoreError::Io(std::io::Error::other(e)))? {
            RunEnded::Exited(output) => Ok(output?),
            RunEnded::Ended => Err(CoreError::ExecTimeout {
                program: program_name(&self.program_display()),
                seconds: self.timeout.as_secs(),
            }),
        }
    }

    async fn wait_for_lock(&self, lock: &std::path::Path) -> Result<std::fs::File> {
        lock_exclusive(lock, self.timeout, &program_name(&self.program_display())).await
    }

    fn program_display(&self) -> String {
        self.program.display().to_string()
    }
}

pub fn try_lock_exclusive(lock: &std::path::Path) -> Result<Option<std::fs::File>> {
    if let Some(parent) = lock.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)?;
    match file.try_lock() {
        Ok(()) => {
            let holder = lock.with_extension("holder");
            let stamp = format!("{} {:?}", std::process::id(), std::time::SystemTime::now());
            let _ = std::fs::write(&holder, stamp);
            Ok(Some(file))
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(CoreError::Io(e)),
    }
}

pub async fn lock_exclusive(
    lock: &std::path::Path,
    timeout: Duration,
    program: &str,
) -> Result<std::fs::File> {
    if let Some(parent) = lock.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)?;
    let holder = lock.with_extension("holder");
    let read_holder = || std::fs::read_to_string(&holder).ok();
    let mut seen = read_holder();
    let mut deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => {
                let stamp = format!("{} {:?}", std::process::id(), std::time::SystemTime::now());
                let _ = std::fs::write(&holder, stamp);
                return Ok(file);
            }
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                // WHY: each holder ahead runs under its own timeout, so the wait is bounded per holder,
                // not for the whole queue.
                let now = read_holder();
                if now != seen {
                    seen = now;
                    deadline = Instant::now() + timeout;
                }
                tokio::time::sleep(LOCK_POLL).await;
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(CoreError::ExecTimeout {
                    program: program.to_string(),
                    seconds: timeout.as_secs(),
                });
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(CoreError::Io(e)),
        }
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Interactive,
    Fed,
    Unfed,
}

pub struct Interactive {
    group: GroupGuard,
    child: tokio::process::Child,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: Option<tokio::process::ChildStdout>,
}

impl Interactive {
    pub fn take_stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        self.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.stdout.take()
    }

    pub async fn end(mut self) {
        self.group.kill();
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(BOUNDED_REAP, self.child.wait()).await;
        self.group.disarm();
    }
}

#[derive(Debug)]
pub struct BoundedOutput {
    pub tail: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
}

enum Ended {
    Left,
    Exited(std::io::Result<std::process::ExitStatus>),
    TimedOut,
    Cancelled,
}

enum RunEnded {
    Exited(std::io::Result<ExecOutput>),
    Ended,
}

struct CancelOnDrop(Option<Arc<Notify>>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take()
            && !finish::stopping()
        {
            cancel.notify_one();
        }
    }
}

// WHY: owned by its own task, so a caller a stop drops leaves the run reading its pipes and keeping
// its deadline, where an orphan would die on its next write or never end.
struct Run {
    program: String,
    child: tokio::process::Child,
    group: GroupGuard,
    stdout: tokio::process::ChildStdout,
    stderr: Option<tokio::process::ChildStderr>,
    stdin: Option<(tokio::process::ChildStdin, Vec<u8>)>,
    deadline: tokio::time::Instant,
    window: Option<Duration>,
    writing: Option<Writing>,
    cancel: Arc<Notify>,
    ends_with_child: bool,
    _held: Option<std::fs::File>,
    _holding: Vec<Arc<dyn RunHold>>,
    _repo: Option<holds::RepoHold>,
    _live: finish::Live,
}

impl Run {
    async fn drive(self) -> RunEnded {
        let Run {
            program,
            mut child,
            mut group,
            mut stdout,
            mut stderr,
            stdin,
            deadline,
            mut window,
            writing,
            cancel,
            ends_with_child,
            _held,
            _holding,
            _repo,
            _live,
        } = self;
        let mut stop = finish::stop_watch();
        let finished = {
            let work = async {
                let (mut out, mut err) = (Vec::new(), Vec::new());
                let write_stdin = async {
                    if let Some((mut pipe, data)) = stdin {
                        pipe.write_all(&data).await?;
                    }
                    Ok::<(), std::io::Error>(())
                };
                let read_err = async {
                    match stderr.as_mut() {
                        Some(pipe) => pipe.read_to_end(&mut err).await.map(drop),
                        None => Ok(()),
                    }
                };
                let exited = Notify::new();
                let piped = async {
                    let (out_res, err_res, in_res) =
                        tokio::join!(stdout.read_to_end(&mut out), read_err, write_stdin);
                    out_res.map(drop).and(err_res).and(in_res)
                };
                let drained = async {
                    exited.notified().await;
                    match ends_with_child {
                        true => tokio::time::sleep(BOUNDED_DRAIN).await,
                        false => std::future::pending().await,
                    }
                };
                let (read, status) = tokio::join!(
                    async {
                        tokio::select! {
                            read = piped => read,
                            () = drained => Ok(()),
                        }
                    },
                    async {
                        let status = child.wait().await;
                        exited.notify_one();
                        status
                    },
                );
                let status = status?;
                read?;
                Ok(ExecOutput {
                    stdout: String::from_utf8_lossy(&out).into_owned(),
                    stderr: strip_msys_tmp_warning(&String::from_utf8_lossy(&err)).into_owned(),
                    exit_code: status.code(),
                })
            };
            tokio::pin!(work);
            let mut held = false;
            loop {
                let until = finish::deadline(deadline, window, *stop.borrow_and_update());
                tokio::select! {
                    output = &mut work => break Some(output),
                    _ = tokio::time::sleep_until(until) => {
                        if until < deadline && writing.as_ref().is_some_and(|writing| writing()) {
                            if !held {
                                tracing::info!("`{program}` is mid-write at its stop's window; it runs until the write ends");
                                held = true;
                            }
                            window = window.map(|window| window + WRITE_RECHECK);
                        } else {
                            break None;
                        }
                    }
                    _ = cancel.notified() => break None,
                    () = finish::ended() => break None,
                    Ok(()) = stop.changed() => {}
                }
            }
        };
        match finished {
            Some(output) => {
                // WHY: Windows refuses to move a directory a process sits in.
                #[cfg(windows)]
                if ends_with_child && let Some(job) = &group.job {
                    end_tree(job).await;
                }
                // WHY: the child has been reaped here, so the guard must not fire on its pid.
                group.disarm();
                if ends_with_child {
                    discard_rest(stdout);
                    if let Some(stderr) = stderr {
                        discard_rest(stderr);
                    }
                }
                RunEnded::Exited(output)
            }
            None => {
                tracing::warn!("`{program}` ran past its timeout or a stop's window; ending it");
                group.terminate(&mut child, writing.is_some()).await;
                RunEnded::Ended
            }
        }
    }
}

// WHY: on Unix a leftover process gets SIGPIPE on its next write once the pipe's read end closes.
fn discard_rest(mut pipe: impl tokio::io::AsyncRead + Unpin + Send + 'static) {
    tokio::spawn(async move { tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await });
}

// WHY: `kill_on_drop` reaches only the child. On Windows the tree is a kill-on-close job, so it ends
// with a killed server, and a disarmed guard clears that first to leave a finished run's processes alone.
struct GroupGuard {
    record: RunRecord,
    whole_session: bool,
    #[cfg(unix)]
    pgid: Option<u32>,
    #[cfg(windows)]
    job: Option<job::JobObject>,
}

impl GroupGuard {
    fn new(child: &tokio::process::Child, fate: Fate) -> Result<Self> {
        let record = RunRecord::new(child.id(), fate);
        #[cfg(unix)]
        {
            Ok(Self {
                record,
                whole_session: false,
                pgid: child.id(),
            })
        }
        #[cfg(windows)]
        {
            let job = match fate {
                Fate::Ends => job::JobObject::kill_on_close(),
                Fate::Kept => job::JobObject::without_limits(),
            };
            let job = job
                .and_then(|job| job.adopt(child).map(|()| job))
                .inspect_err(|e| tracing::warn!("a stopped run's descendants may outlive it: {e}"))
                .ok();
            let resumed = child
                .id()
                .ok_or_else(|| std::io::Error::other("child already reaped"))
                .and_then(job::resume_process);
            match resumed {
                Ok(()) => Ok(Self {
                    record,
                    whole_session: false,
                    job,
                }),
                Err(e) => {
                    if let Some(job) = &job {
                        job.terminate();
                    }
                    Err(CoreError::Io(e))
                }
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = fate;
            Ok(Self {
                record,
                whole_session: false,
            })
        }
    }

    fn kill(&self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            unsafe { libc::killpg(pgid as libc::pid_t, libc::SIGKILL) };
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
    }

    async fn end_tree(&self) {
        #[cfg(unix)]
        if let Some(leader) = self.pgid {
            let _ = tokio::task::spawn_blocking(move || sessions::end_session(leader)).await;
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            end_tree(job).await;
        }
        self.kill();
    }

    // WHY: SIGTERM first, so a `git` removes its `index.lock` on its way out. A writing run's git
    // gets the whole grace, since its parent exits at once and the unreaped leader hides the rest of
    // the group. Windows has no such signal for a windowless child, so its tree is ended at once.
    async fn terminate(&mut self, child: &mut tokio::process::Child, writes: bool) {
        #[cfg(not(unix))]
        let _ = writes;
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            unsafe { libc::killpg(pgid as libc::pid_t, libc::SIGTERM) };
            let started = Instant::now();
            while (writes || !exited_unreaped(pgid)) && started.elapsed() < TERM_GRACE {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        self.kill();
        let _ = tokio::time::timeout(BOUNDED_REAP, child.wait()).await;
        self.disarm();
    }

    fn disarm(&mut self) {
        self.record.release();
        #[cfg(unix)]
        {
            self.pgid = None;
        }
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            job.keep_on_close();
        }
    }
}

// WHY: left unreaped, the leader keeps its group id from reuse while the group's stragglers are killed.
#[cfg(unix)]
pub(crate) fn exited_unreaped(pid: u32) -> bool {
    // SAFETY: an all-zero siginfo_t is a valid out-parameter, and WNOWAIT leaves the child to `wait`.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let found = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    found == 0 && unsafe { info.si_pid() } != 0
}

// WHY: an unreaped leader keeps its session's id from reuse while the rest of the session is ended.
#[cfg(unix)]
async fn left_unreaped(leader: Option<u32>) {
    while leader.is_some_and(|pid| !exited_unreaped(pid)) {
        tokio::time::sleep(EXIT_POLL).await;
    }
}

#[cfg(not(unix))]
async fn left_unreaped(_: Option<u32>) {
    std::future::pending().await
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(leader) = self.pgid.filter(|_| self.whole_session) {
            sessions::kill_session(leader);
        }
        self.kill();
        self.record.release();
    }
}

/// The last `cap` bytes written, whichever pipe they came from.
struct Ring {
    bytes: VecDeque<u8>,
    cap: usize,
    wrapped: bool,
}

impl Ring {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend(chunk);
        if self.bytes.len() > self.cap {
            self.bytes.drain(..self.bytes.len() - self.cap);
            self.wrapped = true;
        }
    }

    fn into_tail(mut self) -> String {
        let bytes = self.bytes.make_contiguous();
        // The cut may land inside a character; start at the next whole one.
        let skip = if self.wrapped {
            bytes.iter().take_while(|b| **b & 0xC0 == 0x80).count()
        } else {
            0
        };
        String::from_utf8_lossy(&bytes[skip..]).into_owned()
    }
}

/// A child's stdout and stderr, read into one ring until each closes.
struct Pipes {
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
    out_chunk: Vec<u8>,
    err_chunk: Vec<u8>,
    ring: Ring,
}

impl Pipes {
    fn new(child: &mut tokio::process::Child, ring_bytes: usize) -> Self {
        Self {
            stdout: Some(child.stdout.take().expect("stdout piped")),
            stderr: child.stderr.take(),
            out_chunk: vec![0; BOUNDED_READ_CHUNK],
            err_chunk: vec![0; BOUNDED_READ_CHUNK],
            ring: Ring {
                bytes: VecDeque::new(),
                cap: ring_bytes,
                wrapped: false,
            },
        }
    }

    fn open(&self) -> bool {
        self.stdout.is_some() || self.stderr.is_some()
    }

    /// Takes the next chunk from whichever pipe has one; false once both are closed.
    async fn pump(&mut self) -> bool {
        if !self.open() {
            return false;
        }
        tokio::select! {
            read = read_chunk(&mut self.stdout, &mut self.out_chunk) => match read {
                Ok(n) if n > 0 => self.ring.push(&self.out_chunk[..n]),
                _ => self.stdout = None,
            },
            read = read_chunk(&mut self.stderr, &mut self.err_chunk) => match read {
                Ok(n) if n > 0 => self.ring.push(&self.err_chunk[..n]),
                _ => self.stderr = None,
            },
        }
        true
    }
}

/// Waits forever on a closed pipe, so `select!` only ever hears from the open ones.
async fn read_chunk<R: AsyncRead + Unpin>(
    pipe: &mut Option<R>,
    chunk: &mut [u8],
) -> std::io::Result<usize> {
    match pipe {
        Some(pipe) => pipe.read(chunk).await,
        None => std::future::pending().await,
    }
}

#[cfg(windows)]
const TREE_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Polls `done` until it holds or `limit` passes; true if it held.
pub async fn wait_until(mut done: impl FnMut() -> bool, limit: std::time::Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while !done() {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    true
}

pub struct SupervisedChild {
    child: tokio::process::Child,
    #[cfg(windows)]
    job: Option<Arc<job::JobObject>>,
}

pub struct TreeKiller {
    pub pid: Option<u32>,
    #[cfg(windows)]
    job: Option<Arc<job::JobObject>>,
}

impl TreeKiller {
    pub fn kill(&self) {
        let Some(pid) = self.pid else { return };
        // SAFETY: the child leads its own process group, so only what it started gets the signal.
        #[cfg(unix)]
        unsafe {
            libc::kill(-(pid as i32), libc::SIGTERM);
        }
        #[cfg(windows)]
        match &self.job {
            // WHY: `taskkill /T` follows parent ids, so it misses what an exited process started.
            Some(job) => job.terminate(),
            None => {
                use std::os::windows::process::CommandExt as _;
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .creation_flags(0x0800_0000)
                    .output();
            }
        }
    }
}

#[cfg(windows)]
async fn end_tree(job: &job::JobObject) {
    job.terminate();
    if !wait_until(|| job.is_empty(), TREE_EXIT_WAIT).await {
        tracing::warn!("a child's process tree outlived {TREE_EXIT_WAIT:?}");
    }
}

impl SupervisedChild {
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn take_stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        self.child.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.child.stderr.take()
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    /// On Windows, also ends the child's tree and waits for it, so an exit means nothing it
    /// started still holds files open.
    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await?;
        #[cfg(windows)]
        if let Some(job) = &self.job {
            end_tree(job).await;
        }
        Ok(status)
    }

    pub fn killer(&self) -> TreeKiller {
        TreeKiller {
            pid: self.child.id(),
            #[cfg(windows)]
            job: self.job.clone(),
        }
    }

    pub fn kill_blocking(&self) {
        self.killer().kill();
    }
}

/// The mirror of `spawn_supervised`: a child that must *outlive* us.
///
/// `DETACHED_PROCESS` leaves the console but not an inherited job object, so a
/// kill-on-close job — OpenSSH makes one per session — takes the "orphan" down
/// with its parent. `CREATE_BREAKAWAY_FROM_JOB` leaves the job too, and a job
/// that forbids breakaway fails the spawn outright, hence the retry.
///
/// On Unix the child gets its own session, not just a process group: a group
/// left in a terminal's session is a background job there, and the server's
/// `bash -lic` PATH probe answers that with `SIGTTIN` to the whole group,
/// freezing the server when the app was started from a terminal.
pub fn spawn_orphan(cmd: &mut tokio::process::Command) -> std::io::Result<tokio::process::Child> {
    #[cfg(unix)]
    {
        // SAFETY: setsid is async-signal-safe and touches no parent state.
        unsafe {
            cmd.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        cmd.spawn()
    }

    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const ERROR_ACCESS_DENIED: i32 = 5;

        cmd.creation_flags(DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
                tracing::warn!("job forbids breakaway; the server will not outlive this process");
                cmd.creation_flags(DETACHED_PROCESS);
                cmd.spawn()
            }
            other => other,
        }
    }
}

pub fn spawn_supervised(cmd: &mut tokio::process::Command) -> std::io::Result<SupervisedChild> {
    cmd.kill_on_drop(true);

    #[cfg(windows)]
    {
        let job = match job::JobObject::kill_on_close() {
            Ok(job) => Some(job),
            Err(e) => {
                tracing::warn!("job object unavailable, child tree may outlive us: {e}");
                None
            }
        };
        let child = cmd.spawn()?;
        let job = job.filter(|job| {
            job.adopt(&child)
                .inspect_err(|e| {
                    tracing::warn!("could not join child to job, tree may outlive us: {e}")
                })
                .is_ok()
        });
        Ok(SupervisedChild {
            child,
            job: job.map(Arc::new),
        })
    }

    #[cfg(not(windows))]
    Ok(SupervisedChild {
        child: cmd.spawn()?,
    })
}

fn program_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
        .to_string()
}

const MSYS_TMP_WARNING: &str = "warning: could not find /tmp, please create!";

pub fn strip_msys_tmp_warning(text: &str) -> Cow<'_, str> {
    if !text.contains(MSYS_TMP_WARNING) {
        return Cow::Borrowed(text);
    }
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().ends_with(MSYS_TMP_WARNING))
        .collect();
    Cow::Owned(kept.join("\n").trim().to_string())
}

fn tail(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let skip = trimmed.chars().count() - max_chars;
        trimmed.chars().skip(skip).collect()
    }
}
