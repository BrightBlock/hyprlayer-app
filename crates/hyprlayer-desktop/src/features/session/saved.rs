//! A JSON file in this client's config dir: saves coalesce through one writer task and land once
//! `delay` passes with no newer one, and `flush` writes any pending save at once, for quitting.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::io::Io;

pub struct Saved<T> {
    path: PathBuf,
    pending: Arc<Mutex<Option<T>>>,
    /// Serializes disk writes so `flush` waits for an in-flight write without blocking `save`.
    write_lock: Arc<Mutex<()>>,
    notify: UnboundedSender<()>,
}

impl<T: Serialize + Send + 'static> Saved<T> {
    /// The file's value, or the default when it is missing or unreadable.
    pub fn load(config_dir: &Path, name: &str, delay: Duration, io: Io) -> (Self, T)
    where
        T: DeserializeOwned + Default,
    {
        let path = config_dir.join(name);
        let value = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let pending: Arc<Mutex<Option<T>>> = Arc::default();
        let write_lock: Arc<Mutex<()>> = Arc::default();
        let (notify, mut rx) = unbounded_channel();
        let (w_path, w_pending, w_lock) = (path.clone(), pending.clone(), write_lock.clone());
        io.handle().spawn(async move {
            while rx.recv().await.is_some() {
                if !delay.is_zero() {
                    while let Ok(Some(())) = tokio::time::timeout(delay, rx.recv()).await {}
                } else {
                    while rx.try_recv().is_ok() {}
                }
                let (path, pending, write_lock) =
                    (w_path.clone(), w_pending.clone(), w_lock.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    write_pending(&path, &pending, &write_lock)
                })
                .await;
            }
        });
        let saved = Self {
            path,
            pending,
            write_lock,
            notify,
        };
        (saved, value)
    }

    pub fn save(&self, value: T) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
        let _ = self.notify.send(());
    }

    pub fn flush(&self) {
        write_pending(&self.path, &self.pending, &self.write_lock);
    }
}

/// Takes the latest pending value after acquiring the write lock, so `save` never blocks on I/O
/// while `flush` still waits for an in-flight write to finish.
fn write_pending<T: Serialize>(path: &Path, pending: &Mutex<Option<T>>, write_lock: &Mutex<()>) {
    let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
    let value = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(value) = value else {
        return;
    };
    let json = match serde_json::to_vec_pretty(&value) {
        Ok(bytes) => bytes,
        Err(e) => {
            log::warn!("could not encode {}: {e}", path.display());
            return;
        }
    };
    // A crash mid-write leaves the previous file whole.
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, json).and_then(|()| std::fs::rename(&tmp, path)) {
        log::warn!("could not save {}: {e}", path.display());
    }
}
