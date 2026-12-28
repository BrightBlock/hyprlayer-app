use std::io::Write;
use std::path::Path;
use std::process::ChildStdin;
use std::sync::{Mutex, PoisonError};

// WHY: a killed test runs no Drop, so `sandbox_keeper` holds the other end of this pipe and, when it closes without a
// `done`, ends the servers and containers named on it and removes the folder.
pub(crate) struct Keeper(Option<Mutex<ChildStdin>>);

impl Keeper {
    pub(crate) fn start(folder: &Path) -> Self {
        let keeper = Self(pipe().map(Mutex::new));
        if std::env::var_os("HYPRLAYER_E2E_KEEP").is_none() {
            keeper.tell(&format!("folder {}", folder.display()));
        }
        keeper
    }

    pub(crate) fn server(&self, pid: u32) {
        self.tell(&format!("server {pid}"));
    }

    pub(crate) fn container(&self, name: &str) {
        self.tell(&format!("container {name}"));
    }

    fn tell(&self, line: &str) {
        if let Some(pipe) = &self.0 {
            let _ = writeln!(
                pipe.lock().unwrap_or_else(PoisonError::into_inner),
                "{line}"
            );
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.tell("done");
    }
}

#[cfg(unix)] // windows: each sandbox's kill-on-close job ends its servers, and e2e.ps1 removes the run's temp folder
fn pipe() -> Option<ChildStdin> {
    use std::process::{Command, Stdio};
    let program = crate::journey::target_and_profile()
        .1
        .join("sandbox_keeper");
    Command::new(&program)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .and_then(|mut detaching| {
            let pipe = detaching.stdin.take();
            detaching.wait().map(|_| pipe)
        })
        .unwrap_or_else(|e| {
            eprintln!(
                "[e2e] {} did not start ({e}): if this process is killed, its server and sandbox stay",
                program.display()
            );
            None
        })
}

#[cfg(windows)] // windows: as above, nothing to keep
fn pipe() -> Option<ChildStdin> {
    None
}
