//! Unsent composer text per session, kept in memory and in this client's own state file (the
//! webview keeps its drafts in its own storage). An empty draft is never stored.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::io::Io;

const FILE: &str = "native-drafts.json";
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

pub struct Drafts {
    path: PathBuf,
    /// By `<host>/<session id>`, so two hosts' sessions never share one.
    texts: BTreeMap<String, String>,
    io: Io,
    /// Typing saves once it pauses; only the newest write lands.
    latest: Arc<AtomicU64>,
}

impl Drafts {
    pub fn load(config_dir: &Path, io: Io) -> Self {
        let path = config_dir.join(FILE);
        let texts = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            texts,
            io,
            latest: Arc::default(),
        }
    }

    pub fn get(&self, key: &str) -> &str {
        self.texts.get(key).map_or("", String::as_str)
    }

    pub fn set(&mut self, key: &str, text: &str) {
        let changed = if text.trim().is_empty() {
            self.texts.remove(key).is_some()
        } else {
            self.texts.insert(key.into(), text.into()).as_deref() != Some(text)
        };
        if changed {
            self.save();
        }
    }

    fn save(&self) {
        let generation = self.latest.fetch_add(1, Ordering::Relaxed) + 1;
        let (path, latest) = (self.path.clone(), self.latest.clone());
        let json = serde_json::to_vec_pretty(&self.texts).unwrap_or_default();
        self.io.handle().spawn(async move {
            tokio::time::sleep(SAVE_DEBOUNCE).await;
            if latest.load(Ordering::Relaxed) != generation {
                return;
            }
            let tmp = path.with_extension("json.tmp");
            let saved = match tokio::fs::write(&tmp, json).await {
                Ok(()) => tokio::fs::rename(&tmp, &path).await,
                Err(e) => Err(e),
            };
            if let Err(e) = saved {
                log::warn!("could not save drafts to {}: {e}", path.display());
            }
        });
    }
}
