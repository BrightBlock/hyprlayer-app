//! A JSON file with one writer: read once at launch, saved on the io thread.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::io::Io;

/// The file's value and whether it was there. A missing or unreadable file starts from defaults.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> (T, bool) {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str(&raw) {
            Ok(value) => (value, true),
            Err(e) => {
                // Kept for a look rather than overwritten by the first save.
                log::warn!(
                    "{} is unreadable ({e}); starting from defaults",
                    path.display()
                );
                let _ = std::fs::rename(path, path.with_extension("json.bad"));
                (T::default(), true)
            }
        },
        Err(_) => (T::default(), false),
    }
}

pub struct Writer(UnboundedSender<String>);

impl Writer {
    pub fn new(path: PathBuf, io: &Io) -> Self {
        let (writes, mut rx) = unbounded_channel::<String>();
        io.handle().spawn(async move {
            while let Some(raw) = rx.recv().await {
                let raw = std::iter::from_fn(|| rx.try_recv().ok())
                    .last()
                    .unwrap_or(raw);
                let path = path.clone();
                // A crash mid-write leaves the previous file whole.
                let written = tokio::task::spawn_blocking(move || {
                    let tmp = path.with_extension("json.tmp");
                    std::fs::write(&tmp, raw)
                        .and_then(|()| std::fs::rename(&tmp, &path))
                        .map_err(|e| (path, e))
                });
                if let Ok(Err((path, e))) = written.await {
                    log::warn!("could not save {}: {e}", path.display());
                }
            }
        });
        Self(writes)
    }

    /// Skips to the newest pending value.
    pub fn save(&self, value: &impl Serialize) {
        if let Ok(raw) = serde_json::to_string(value) {
            let _ = self.0.send(raw);
        }
    }
}
