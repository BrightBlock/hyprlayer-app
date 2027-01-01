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

struct PendingPair<A, B> {
    first: Option<A>,
    second: Option<B>,
}

pub struct SavedPair<A, B> {
    first_path: PathBuf,
    second_path: PathBuf,
    pending: Arc<Mutex<PendingPair<A, B>>>,
    write_lock: Arc<Mutex<()>>,
    notify: UnboundedSender<()>,
}

fn load_json<T: DeserializeOwned + Default>(path: &Path) -> T {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(e) => {
                set_aside(path, &e);
                T::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => T::default(),
        Err(e) => {
            log::warn!("could not read {}: {e}", path.display());
            T::default()
        }
    }
}

fn write_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    serde_json::to_vec_pretty(value)
        .map_err(std::io::Error::from)
        .and_then(|json| std::fs::write(&tmp, json))
        .and_then(|()| std::fs::rename(&tmp, path))
}

impl<A: Serialize + Send + 'static, B: Serialize + Send + 'static> SavedPair<A, B> {
    pub fn load(
        config_dir: &Path,
        first_name: &str,
        second_name: &str,
        delay: Duration,
        io: Io,
    ) -> (Self, A, B)
    where
        A: DeserializeOwned + Default,
        B: DeserializeOwned + Default,
    {
        let first_path = config_dir.join(first_name);
        let second_path = config_dir.join(second_name);
        let first_val = load_json(&first_path);
        let second_val = load_json(&second_path);
        let pending = Arc::new(Mutex::new(PendingPair {
            first: None,
            second: None,
        }));
        let write_lock: Arc<Mutex<()>> = Arc::default();
        let (notify, mut rx) = unbounded_channel();
        let (w_first, w_second, w_pending, w_lock) = (
            first_path.clone(),
            second_path.clone(),
            pending.clone(),
            write_lock.clone(),
        );
        io.handle().spawn(async move {
            while rx.recv().await.is_some() {
                if !delay.is_zero() {
                    while let Ok(Some(())) = tokio::time::timeout(delay, rx.recv()).await {}
                } else {
                    while rx.try_recv().is_ok() {}
                }
                let (fp, sp, pending, write_lock) = (
                    w_first.clone(),
                    w_second.clone(),
                    w_pending.clone(),
                    w_lock.clone(),
                );
                let _ = tokio::task::spawn_blocking(move || {
                    write_pending_pair(&fp, &sp, &pending, &write_lock)
                })
                .await;
            }
        });
        let saved = Self {
            first_path,
            second_path,
            pending,
            write_lock,
            notify,
        };
        (saved, first_val, second_val)
    }

    pub fn save(&self, first: Option<A>, second: Option<B>) {
        if first.is_none() && second.is_none() {
            return;
        }
        let mut slot = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(first) = first {
            slot.first = Some(first);
        }
        if let Some(second) = second {
            slot.second = Some(second);
        }
        drop(slot);
        let _ = self.notify.send(());
    }

    pub fn flush(&self) -> bool {
        write_pending_pair(
            &self.first_path,
            &self.second_path,
            &self.pending,
            &self.write_lock,
        )
    }
}

fn write_pending_pair<A: Serialize, B: Serialize>(
    first_path: &Path,
    second_path: &Path,
    pending: &Mutex<PendingPair<A, B>>,
    write_lock: &Mutex<()>,
) -> bool {
    let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
    let (first, second) = {
        let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
        (slot.first.take(), slot.second.take())
    };
    if let Some(first_val) = first
        && let Err(e) = write_atomic(first_path, &first_val)
    {
        log::warn!("could not save {}: {e}", first_path.display());
        let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
        slot.first.get_or_insert(first_val);
        if let Some(second_val) = second {
            slot.second.get_or_insert(second_val);
        }
        return false;
    }
    if let Some(second_val) = second
        && let Err(e) = write_atomic(second_path, &second_val)
    {
        log::warn!("could not save {}: {e}", second_path.display());
        let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
        slot.second.get_or_insert(second_val);
        return false;
    }
    true
}

impl<T: Serialize + Send + 'static> Saved<T> {
    /// The file's value, or the default when it is missing or unreadable.
    pub fn load(config_dir: &Path, name: &str, delay: Duration, io: Io) -> (Self, T)
    where
        T: DeserializeOwned + Default,
    {
        let path = config_dir.join(name);
        let value = load_json(&path);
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

    pub fn save_now(&self, value: T) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
        self.flush();
    }

    // WHY: a failed write stays pending, so nothing pending means the last value is on disk.
    pub fn flush(&self) -> bool {
        write_pending(&self.path, &self.pending, &self.write_lock)
    }
}

fn set_aside(path: &Path, err: &serde_json::Error) {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("saved");
    let ext = path.extension().and_then(|s| s.to_str());
    let candidate = |n: usize| {
        let suffix = match n {
            0 => "damaged".to_string(),
            n => format!("damaged-{n}"),
        };
        let name = match ext {
            Some(ext) => format!("{stem}.{suffix}.{ext}"),
            None => format!("{stem}.{suffix}"),
        };
        path.with_file_name(name)
    };
    let aside = (0usize..)
        .map(candidate)
        .find(|target| !target.exists())
        .unwrap_or_else(|| candidate(0));
    match std::fs::rename(path, &aside) {
        Ok(()) => log::warn!(
            "{} is damaged ({err}); moved aside to {}",
            path.display(),
            aside.display()
        ),
        Err(e) => log::warn!(
            "{} is damaged ({err}); could not move aside to {}: {e}",
            path.display(),
            aside.display()
        ),
    }
}

/// Takes the latest pending value after acquiring the write lock, so `save` never blocks on I/O
/// while `flush` still waits for an in-flight write to finish.
fn write_pending<T: Serialize>(
    path: &Path,
    pending: &Mutex<Option<T>>,
    write_lock: &Mutex<()>,
) -> bool {
    let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
    let value = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(value) = value else {
        return true;
    };
    let written = write_atomic(path, &value);
    if let Err(e) = &written {
        log::warn!("could not save {}: {e}", path.display());
        let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.get_or_insert(value);
    }
    written.is_ok()
}
