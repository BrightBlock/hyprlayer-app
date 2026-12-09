//! A JSON file in this client's config dir: saves coalesce through one writer task and land once
//! `delay` passes with no newer one, and `flush` writes any pending save at once, for quitting.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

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
                    loop {
                        match tokio::time::timeout(delay, rx.recv()).await {
                            Ok(Some(())) => continue,
                            Ok(None) | Err(_) => break,
                        }
                    }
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use serde::{Deserialize, Serialize};

    use super::Saved;
    use crate::io::Io;

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default, Deserialize)]
    struct Counted {
        text: String,
        #[serde(skip)]
        serializations: Arc<AtomicUsize>,
    }

    impl Serialize for Counted {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.serializations.fetch_add(1, Ordering::Relaxed);
            #[derive(Serialize)]
            struct Wire<'a> {
                text: &'a str,
            }
            Wire { text: &self.text }.serialize(serializer)
        }
    }

    #[test]
    fn saves_coalesce_off_caller_thread_and_never_block_on_write_lock() {
        let root = std::env::temp_dir().join(format!("hl-saved-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let _dir = TempDir(root.clone());
        let io = Io::start();
        let serializations = Arc::new(AtomicUsize::new(0));
        let (saved, initial): (Saved<Counted>, Counted) =
            Saved::load(&root, "drafts.json", Duration::from_millis(80), io);
        assert!(initial.text.is_empty());

        // Hold the write lock as if an fs::write/rename were in flight; save must not block
        // and must not serialize synchronously on the caller thread.
        {
            let _in_flight = saved.write_lock.lock().unwrap();
            for i in 0..50 {
                saved.save(Counted {
                    text: format!("draft-{i}"),
                    serializations: serializations.clone(),
                });
            }
            assert_eq!(serializations.load(Ordering::Relaxed), 0);
        }

        // Wait past the debounce so the single writer task flushes once with the final value.
        let path = root.join("drafts.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(path.exists(), "debounced save should land on disk");
        assert_eq!(serializations.load(Ordering::Relaxed), 1);
        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk["text"], "draft-49");

        // `flush()` writes an immediate update synchronously.
        saved.save(Counted {
            text: "flushed".into(),
            serializations: serializations.clone(),
        });
        saved.flush();
        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk["text"], "flushed");
    }
}
