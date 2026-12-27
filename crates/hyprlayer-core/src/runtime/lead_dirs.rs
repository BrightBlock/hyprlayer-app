//! The directories a Lead's session owns under the app's data directory.

use std::path::{Path, PathBuf};

use crate::store::Db;

const SCRATCH: &str = "lead-scratch";
const CODEX_HOME: &str = "codex-lead";
const CODEX_SIGN_IN_HOME: &str = "codex-lead-sign-in";

pub(crate) fn scratch(app_data_dir: &Path, session_id: &str) -> PathBuf {
    app_data_dir.join(SCRATCH).join(session_id)
}

pub(crate) fn codex_home(app_data_dir: &Path, session_id: &str) -> PathBuf {
    app_data_dir.join(CODEX_HOME).join(session_id)
}

// WHY: outside `CODEX_HOME`, so no Lead's end takes the sign-in every Lead shares.
pub(crate) fn codex_sign_in_home(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(CODEX_SIGN_IN_HOME)
}

pub(crate) fn remove(app_data_dir: &Path, session_id: &str) {
    [scratch, codex_home]
        .map(|dir| dir(app_data_dir, session_id))
        .iter()
        .for_each(|dir| match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("{} was not removed: {e}", dir.display())
            }
            _ => {}
        });
}

/// Removes nothing the store cannot show to be finished.
pub(super) fn prune(app_data_dir: &Path, db: &Db) {
    match db.finished_lead_session_ids() {
        Ok(ids) => ids.iter().for_each(|id| remove(app_data_dir, id)),
        Err(e) => tracing::warn!("Lead directories were not pruned: {e}"),
    }
}
