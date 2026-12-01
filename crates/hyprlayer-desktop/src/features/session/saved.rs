//! A JSON file in this client's config dir: a save lands once `delay` passes with no newer one,
//! and `flush` writes a pending save at once, for quitting.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::io::Io;

pub struct Saved {
    path: PathBuf,
    io: Io,
    delay: Duration,
    pending: Arc<Mutex<Option<Vec<u8>>>>,
    latest: Arc<AtomicU64>,
}

impl Saved {
    /// The file's value, or the default when it is missing or unreadable.
    pub fn load<T: DeserializeOwned + Default>(
        config_dir: &Path,
        name: &str,
        delay: Duration,
        io: Io,
    ) -> (Self, T) {
        let path = config_dir.join(name);
        let value = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let saved = Self {
            path,
            io,
            delay,
            pending: Arc::default(),
            latest: Arc::default(),
        };
        (saved, value)
    }

    pub fn save(&self, value: &impl Serialize) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(serde_json::to_vec_pretty(value).unwrap_or_default());
        let generation = self.latest.fetch_add(1, Ordering::Relaxed) + 1;
        let (path, pending, latest, delay) = (
            self.path.clone(),
            self.pending.clone(),
            self.latest.clone(),
            self.delay,
        );
        self.io.handle().spawn(async move {
            tokio::time::sleep(delay).await;
            if latest.load(Ordering::Relaxed) == generation {
                let _ = tokio::task::spawn_blocking(move || write(&path, &pending)).await;
            }
        });
    }

    pub fn flush(&self) {
        write(&self.path, &self.pending);
    }
}

/// Holds the lock through the write, so a flush waits for a write already under way.
fn write(path: &Path, pending: &Mutex<Option<Vec<u8>>>) {
    let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
    let Some(json) = slot.take() else {
        return;
    };
    // A crash mid-write leaves the previous file whole.
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, json).and_then(|()| std::fs::rename(&tmp, path)) {
        log::warn!("could not save {}: {e}", path.display());
    }
}
