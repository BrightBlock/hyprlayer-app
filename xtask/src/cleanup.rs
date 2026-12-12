//! Undo steps a run must take however it ends: locking the release keychain, removing its build containers,
//! stopping its build on the Windows host. Each runs once, when its `OnExit` drops (a step that finished or
//! failed) or, on SIGHUP, SIGINT or SIGTERM, before the process exits.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

type Hook = Box<dyn FnOnce() + Send>;

/// The pending steps, oldest first, each with what it says once done.
static HOOKS: Mutex<Vec<(u64, String, Hook)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(0);
/// Set once a signal's cleanup has begun: the process ends there, with the signal's exit code.
static STOPPING: AtomicBool = AtomicBool::new(false);
/// The thread that runs that cleanup, the one thread that still starts commands then.
static CLEANER: std::sync::OnceLock<std::thread::ThreadId> = std::sync::OnceLock::new();

/// Waits for the end a signal began, if one did, unless this is the thread running its cleanup. A signal
/// reaches the children too, so the step they were in fails at once; without this its error would print, the
/// next step start, or the process exit, before the cleanup finished. Called before each command starts and
/// before the process ends.
pub fn yield_to_signal() {
    while STOPPING.load(Ordering::SeqCst) && CLEANER.get() != Some(&std::thread::current().id()) {
        std::thread::park();
    }
}

fn hooks() -> std::sync::MutexGuard<'static, Vec<(u64, String, Hook)>> {
    HOOKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs its step when dropped, unless a signal ran it first.
#[must_use = "the step runs when this drops"]
pub struct OnExit(u64);

/// Registers `step`; `done` is what a signal's message says once it ran, as "the release keychain is locked".
pub fn on_exit(done: impl Into<String>, step: impl FnOnce() + Send + 'static) -> OnExit {
    signals::install();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    hooks().push((id, done.into(), Box::new(step)));
    OnExit(id)
}

impl OnExit {
    fn take(&self) -> Option<Hook> {
        let mut hooks = hooks();
        hooks
            .iter()
            .position(|(id, ..)| *id == self.0)
            .map(|i| hooks.remove(i).2)
    }

    /// Drops the step without running it: what it would undo is now meant to stay.
    pub fn cancel(self) {
        drop(self.take());
        std::mem::forget(self);
    }
}

impl Drop for OnExit {
    fn drop(&mut self) {
        if let Some(step) = self.take() {
            step();
        }
    }
}

/// Runs every pending step, newest first, and returns what each says.
#[cfg(unix)]
fn run_all() -> Vec<String> {
    let pending = std::mem::take(&mut *hooks());
    pending
        .into_iter()
        .rev()
        .map(|(_, done, step)| {
            step();
            done
        })
        .collect()
}

#[cfg(unix)]
mod signals {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::Once;

    /// The write end of the self-pipe: a signal handler may only write(2), so a thread does the rest.
    static PIPE: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_signal(signal: libc::c_int) {
        let fd = PIPE.load(Ordering::Relaxed);
        let byte = signal as u8;
        // SAFETY: write(2) is async-signal-safe, and fd is the pipe opened in install.
        unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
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
                let _ = super::CLEANER.set(std::thread::current().id());
                let mut byte = [0u8; 1];
                if reader.read_exact(&mut byte).is_ok() {
                    super::STOPPING.store(true, Ordering::SeqCst);
                    let done = super::run_all();
                    crate::ui::fail(match done.is_empty() {
                        true => format!("stopped by signal {}", byte[0]),
                        false => format!("stopped by signal {}: {}", byte[0], done.join(", ")),
                    });
                    std::process::exit(128 + i32::from(byte[0]));
                }
            });
            [libc::SIGHUP, libc::SIGINT, libc::SIGTERM]
                .into_iter()
                .for_each(|signal| {
                    // SAFETY: on_signal only calls write(2), which is async-signal-safe.
                    unsafe {
                        libc::signal(
                            signal,
                            on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
                        )
                    };
                });
        });
    }
}

#[cfg(not(unix))]
mod signals {
    pub fn install() {}
}
