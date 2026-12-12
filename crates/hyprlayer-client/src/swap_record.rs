//! What an update leaves beside a profile's server before it stops it: the version it puts in
//! place, the one it replaces, and whether that target failed to start. Whoever finds no server
//! running reads it to choose what to start, so an older desktop never restarts the server an
//! update replaced, and the auto-update reads it so it never replaces the same server twice.
//!
//! On this machine it is `<app data dir>/server-swap`; on a host, `~/.hyprlayer/server/swap`.

use std::path::{Path, PathBuf};

use crate::server_version::{self, Fit};

const FILE: &str = "server-swap";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwapRecord {
    pub target: String,
    pub replaced: Option<String>,
    /// The target's binary, for another desktop on this machine that does not ship it.
    pub path: Option<PathBuf>,
    /// The target exited as it started; the replaced version is started instead.
    pub failed: bool,
}

impl SwapRecord {
    pub fn parse(text: &str) -> Option<Self> {
        let mut record = SwapRecord::default();
        for line in text.lines().map(str::trim) {
            match line.split_once('=') {
                Some(("target", v)) => record.target = v.to_string(),
                Some(("replaced", v)) if !v.is_empty() => record.replaced = Some(v.to_string()),
                Some(("path", v)) if !v.is_empty() => record.path = Some(PathBuf::from(v)),
                _ if line == "failed" => record.failed = true,
                _ => {}
            }
        }
        (!record.target.is_empty()).then_some(record)
    }

    pub fn render(&self) -> String {
        let mut text = format!("target={}\n", self.target);
        if let Some(replaced) = &self.replaced {
            text.push_str(&format!("replaced={replaced}\n"));
        }
        if let Some(path) = &self.path {
            text.push_str(&format!("path={}\n", path.display()));
        }
        if self.failed {
            text.push_str("failed\n");
        }
        text
    }

    pub fn read(app_data_dir: &Path) -> Option<Self> {
        std::fs::read_to_string(app_data_dir.join(FILE))
            .ok()
            .and_then(|text| Self::parse(&text))
    }

    pub fn write(&self, app_data_dir: &Path) -> std::io::Result<()> {
        let path = app_data_dir.join(FILE);
        let part = app_data_dir.join(format!("{FILE}.part"));
        std::fs::write(&part, self.render())?;
        std::fs::rename(part, path)
    }

    pub fn remove(app_data_dir: &Path) {
        let _ = std::fs::remove_file(app_data_dir.join(FILE));
    }

    /// Marks this machine's record failed if `version` is its target.
    pub fn mark_failed(app_data_dir: &Path, version: &str) {
        if let Some(record) = Self::read(app_data_dir).filter(|r| r.target == version) {
            let failed = SwapRecord {
                failed: true,
                ..record
            };
            if let Err(e) = failed.write(app_data_dir) {
                log::warn!("could not record that server {version} failed to start: {e}");
            }
        }
    }
}

/// `a` is a newer server than `b`.
fn newer(a: &str, b: &str) -> bool {
    a.trim() != b.trim() && server_version::exact_fit_against(Some(a), b) == Fit::Current
}

/// The version a desktop shipping `own` starts when no server runs. A newer target it can
/// reach starts instead of its own; a target that failed gives way to the version it replaced.
pub fn start(own: &str, record: Option<&SwapRecord>, installed: impl Fn(&str) -> bool) -> String {
    match record {
        Some(r) if r.failed => r
            .replaced
            .clone()
            .filter(|v| installed(v))
            .unwrap_or_else(|| own.to_string()),
        Some(r) if newer(&r.target, own) && installed(&r.target) => r.target.clone(),
        _ => own.to_string(),
    }
}

/// Whether the auto-update may replace `running` with `own`. Not when an update to `own`
/// already failed to start here, or already replaced `running` and it came back: another
/// desktop restarted it, and replacing it again would only loop.
pub fn may_update(own: &str, running: &str, record: Option<&SwapRecord>) -> bool {
    !record.is_some_and(|r| r.target == own && (r.failed || r.replaced.as_deref() == Some(running)))
}
