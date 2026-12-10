use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hyprlayer_client::paths::AppPaths;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Removes a test's temporary directory on drop, including on unwind.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        Self(dir)
    }

    #[allow(dead_code)]
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn app_paths(&self) -> AppPaths {
        AppPaths {
            config: self.0.join("config"),
            data: self.0.join("data"),
            log: self.0.join("logs"),
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
