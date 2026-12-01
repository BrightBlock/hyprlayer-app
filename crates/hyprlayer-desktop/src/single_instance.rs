//! One client per profile: a lock file decides, and a local endpoint lets a second launch ask the
//! first to come forward. Named apart from the Tauri app's, which uses its own plugin.

use std::path::{Path, PathBuf};

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use crate::endpoint;
use crate::io::Io;

pub enum Instance {
    First(Guard),
    /// Another client holds the profile and was asked to focus.
    Second,
}

pub struct Guard {
    lock: std::fs::File,
    endpoint: PathBuf,
}

pub fn acquire(data: &Path) -> std::io::Result<Instance> {
    let lock = std::fs::File::create(data.join("native-instance.lock"))?;
    let endpoint = endpoint::path(data, "native");
    let deadline = crate::relaunch::lock_deadline();
    let mut taken = lock.try_lock();
    while matches!(taken, Err(std::fs::TryLockError::WouldBlock))
        && deadline.is_some_and(|d| std::time::Instant::now() < d)
    {
        std::thread::sleep(std::time::Duration::from_millis(100));
        taken = lock.try_lock();
    }
    match taken {
        Ok(()) => Ok(Instance::First(Guard { lock, endpoint })),
        Err(std::fs::TryLockError::WouldBlock) => {
            if !endpoint::send(&endpoint, b"focus\n") {
                log::warn!(
                    "another client holds this profile but did not answer at {}",
                    endpoint.display()
                );
            }
            Ok(Instance::Second)
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

impl Guard {
    /// Yields once per later launch; the receiver lives as long as the app.
    pub fn serve(self, io: &Io) -> UnboundedReceiver<()> {
        let (tx, rx) = unbounded_channel();
        // Held until the process exits: a quit skips destructors anyway.
        std::mem::forget(self.lock);
        let bound = {
            let _runtime = io.handle().enter();
            endpoint::Listener::bind(&self.endpoint)
        };
        match bound {
            Ok(mut listener) => {
                io.handle().spawn(async move {
                    while let Ok(_stream) = listener.accept().await {
                        if tx.send(()).is_err() {
                            return;
                        }
                    }
                });
            }
            Err(e) => log::error!(
                "a later launch cannot reach this one at {}: {e}",
                self.endpoint.display()
            ),
        }
        rx
    }
}
