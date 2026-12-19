//! Undo steps a run must take however it ends: locking the release keychain, removing its build containers,
//! stopping its build on the Windows host. Each runs once, when its `OnExit` drops (a step that finished or
//! failed) or, on SIGHUP, SIGINT or SIGTERM, before the process exits. A step a drop began when the signal came
//! finishes first; a second signal ends the process at once.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

type Hook = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Pending {
    /// The steps not yet begun, oldest first, each with what it says once done.
    hooks: Vec<(u64, String, Hook)>,
    /// Steps a drop has taken and not finished: a signal's cleanup waits for them before it runs the rest.
    running: usize,
}

static PENDING: Mutex<Pending> = Mutex::new(Pending {
    hooks: Vec::new(),
    running: 0,
});
static FINISHED: Condvar = Condvar::new();
static NEXT: AtomicU64 = AtomicU64::new(0);
/// Set once a signal's cleanup has begun: the process ends there, with the signal's exit code.
static STOPPING: AtomicBool = AtomicBool::new(false);
/// The thread that runs that cleanup.
static CLEANER: std::sync::OnceLock<std::thread::ThreadId> = std::sync::OnceLock::new();

thread_local! {
    /// How many steps this thread is inside: a step a drop began goes on starting its commands after a signal.
    static IN_STEP: Cell<usize> = const { Cell::new(0) };
}

/// Waits for the end a signal began, if one did, unless this thread runs cleanup steps: the cleaner, or a drop
/// in the middle of its step. A signal reaches the children too, so the step they were in fails at once;
/// without this its error would print, the next step start, or the process exit, before the cleanup finished.
/// Called before each command starts and before the process ends.
pub fn yield_to_signal() {
    while STOPPING.load(Ordering::SeqCst)
        && CLEANER.get() != Some(&std::thread::current().id())
        && IN_STEP.get() == 0
    {
        std::thread::park();
    }
}

fn pending() -> std::sync::MutexGuard<'static, Pending> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs its step when dropped, unless a signal ran it first.
#[must_use = "the step runs when this drops"]
pub struct OnExit(u64);

/// Registers `step`; `done` is what a signal's message says once it ran, as "the release keychain is locked".
pub fn on_exit(done: impl Into<String>, step: impl FnOnce() + Send + 'static) -> OnExit {
    signals::install();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    pending().hooks.push((id, done.into(), Box::new(step)));
    OnExit(id)
}

/// Runs `step` as one in flight: a signal's cleanup does not end the process until it returns.
fn run_counted(step: Hook) {
    IN_STEP.set(IN_STEP.get() + 1);
    step();
    IN_STEP.set(IN_STEP.get() - 1);
    pending().running -= 1;
    FINISHED.notify_all();
}

impl OnExit {
    /// Takes the step out, counted as running when `running`.
    fn take(&self, running: bool) -> Option<Hook> {
        let mut pending = pending();
        let step = pending
            .hooks
            .iter()
            .position(|(id, ..)| *id == self.0)
            .map(|i| pending.hooks.remove(i).2);
        if step.is_some() && running {
            pending.running += 1;
        }
        step
    }

    /// Drops the step without running it: what it would undo is now meant to stay.
    pub fn cancel(self) {
        drop(self.take(false));
        std::mem::forget(self);
    }
}

impl Drop for OnExit {
    fn drop(&mut self) {
        // Once a signal's cleanup began, it runs what is left, newest first, rather than this thread beside it.
        yield_to_signal();
        if let Some(step) = self.take(true) {
            run_counted(step);
        }
    }
}

// windows: no signal waits for the children, so only the unix build reads these
#[cfg_attr(not(unix), allow(dead_code))]
struct Forwarded {
    pids: Vec<u32>,
    spawning: usize,
    used: bool,
    signal: Option<i32>,
    last: Option<i32>,
}

static FORWARDED: Mutex<Forwarded> = Mutex::new(Forwarded {
    pids: Vec::new(),
    spawning: 0,
    used: false,
    signal: None,
    last: None,
});
static REAPED: Condvar = Condvar::new();

fn forwarded() -> std::sync::MutexGuard<'static, Forwarded> {
    FORWARDED.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn spawn_forwarded(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    signals::install();
    if forwarded().signal.is_some() {
        yield_to_signal();
    }
    {
        let mut state = forwarded();
        state.spawning += 1;
        state.used = true;
    }
    let child = cmd.spawn();
    let mut state = forwarded();
    state.spawning -= 1;
    if let Ok(child) = &child {
        state.pids.push(child.id());
    }
    REAPED.notify_all();
    child
}

pub fn reaped(pid: u32, code: i32) {
    let mut state = forwarded();
    state.pids.retain(|p| *p != pid);
    if state.signal.is_some() {
        state.last = Some(code);
    }
    REAPED.notify_all();
}

#[cfg(unix)]
fn pass_on(signal: i32) {
    forwarded()
        .pids
        .iter()
        .for_each(|pid| signals::kill(*pid, signal));
}

#[cfg(unix)]
fn waits_for_children() -> bool {
    forwarded().used
}

#[cfg(unix)]
fn wait_for_children(signal: i32) -> Option<i32> {
    let mut state = forwarded();
    state.signal.get_or_insert(signal);
    while state.spawning > 0 || !state.pids.is_empty() {
        state = REAPED.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    state.last
}

#[cfg(unix)]
fn tell(msg: &str) {
    use std::io::Write;
    let _ = std::io::stderr().write_all(format!("\x1b[1;31m✗ {msg}\x1b[0m\n").as_bytes());
}

/// Runs every pending step, newest first, once the steps already running have finished, and returns what each
/// says.
#[cfg(unix)]
fn run_all() -> Vec<String> {
    let mut done = Vec::new();
    loop {
        let mut pending = pending();
        while pending.running > 0 {
            pending = FINISHED.wait(pending).unwrap_or_else(|e| e.into_inner());
        }
        let Some((_, said, step)) = pending.hooks.pop() else {
            return done;
        };
        drop(pending);
        step();
        done.push(said);
    }
}

#[cfg(unix)]
mod signals {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::sync::Once;
    use std::sync::atomic::{AtomicI32, Ordering};

    /// The write end of the self-pipe: a signal handler may only write(2), so a thread does the rest.
    static PIPE: AtomicI32 = AtomicI32::new(-1);

    #[cfg(target_os = "linux")]
    fn sender(info: &libc::siginfo_t) -> libc::pid_t {
        // SAFETY: si_pid is read from a siginfo the kernel filled for this signal.
        unsafe { info.si_pid() }
    }

    #[cfg(not(target_os = "linux"))]
    fn sender(info: &libc::siginfo_t) -> libc::pid_t {
        info.si_pid
    }

    extern "C" fn on_signal(signal: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
        let fd = PIPE.load(Ordering::Relaxed);
        // SAFETY: the kernel passes a valid siginfo to an SA_SIGINFO handler, or none.
        let from_process = unsafe { info.as_ref() }.is_some_and(|i| sender(i) != 0);
        let bytes = [signal as u8, u8::from(from_process)];
        // SAFETY: write(2) is async-signal-safe, and fd is the pipe opened in install.
        unsafe { libc::write(fd, bytes.as_ptr().cast(), 2) };
    }

    pub fn kill(pid: u32, signal: i32) {
        if let Ok(pid) = i32::try_from(pid) {
            // SAFETY: kill(2) takes no pointers; a child that already exited only makes it fail with ESRCH.
            unsafe { libc::kill(pid, signal) };
        }
    }

    fn stop(signal: i32) {
        let _ = super::CLEANER.set(std::thread::current().id());
        let code = super::wait_for_children(signal).unwrap_or(128 + signal);
        let done = super::run_all();
        super::tell(&match done.is_empty() {
            true => format!("stopped by signal {signal}"),
            false => format!("stopped by signal {signal}: {}", done.join(", ")),
        });
        if super::waits_for_children() && code == 128 + signal {
            die_by(signal);
        }
        std::process::exit(code);
    }

    // WHY: a shell abandons the rest of its loop or list only when its job died by SIGINT, not when it exited 130.
    fn die_by(signal: i32) {
        // SAFETY: restoring the default action and signalling this process takes no pointers.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }

    pub fn install() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let mut fds = [0; 2];
            // SAFETY: fds has room for the two descriptors pipe(2) writes.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return;
            }
            PIPE.store(fds[1], Ordering::Relaxed);
            // SAFETY: fds[0] is a fresh descriptor this file now owns alone.
            let mut reader = unsafe { std::fs::File::from_raw_fd(fds[0]) };
            std::thread::spawn(move || {
                let mut got = [0u8; 2];
                while reader.read_exact(&mut got).is_ok() {
                    let (signal, from_process) = (i32::from(got[0]), got[1] == 1);
                    // WHY: the terminal signals the whole foreground group, children included; only a signal sent to this pid alone needs passing on.
                    if from_process {
                        super::pass_on(signal);
                    }
                    if !super::STOPPING.swap(true, Ordering::SeqCst) {
                        std::thread::spawn(move || stop(signal));
                    } else if !super::waits_for_children() {
                        super::tell(&format!(
                            "stopped by a second signal {signal}: the cleanup did not finish"
                        ));
                        std::process::exit(128 + signal);
                    }
                }
            });
            [libc::SIGHUP, libc::SIGINT, libc::SIGTERM]
                .into_iter()
                .for_each(|signal| {
                    // SAFETY: an all-zero sigaction is valid, and on_signal only calls write(2), which is async-signal-safe.
                    unsafe {
                        let mut action: libc::sigaction = std::mem::zeroed();
                        action.sa_sigaction = on_signal
                            as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void)
                            as libc::sighandler_t;
                        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
                        libc::sigemptyset(&mut action.sa_mask);
                        libc::sigaction(signal, &action, std::ptr::null_mut());
                    }
                });
        });
    }
}

#[cfg(not(unix))]
mod signals {
    pub fn install() {}
}
