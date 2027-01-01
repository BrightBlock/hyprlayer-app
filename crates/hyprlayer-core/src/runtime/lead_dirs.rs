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

pub(crate) fn codex_sign_in_home(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(CODEX_SIGN_IN_HOME)
}

pub(crate) fn ensure_dir_writable(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.file_type().is_symlink() && meta.is_dir() {
            let mode = meta.permissions().mode();
            if mode & 0o700 != 0o700 {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode | 0o700))?;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.file_type().is_symlink() {
            let mut perms = meta.permissions();
            if perms.readonly() {
                // WHY: Non-Unix platforms use `set_readonly(false)` to clear the read-only attribute.
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                std::fs::set_permissions(dir, perms)?;
            }
        }
    }
    Ok(())
}

fn make_subtree_writable(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        let wanted = if meta.is_dir() {
            mode | 0o700
        } else {
            mode | 0o600
        };
        if wanted != mode {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(wanted))?;
        }
    }
    #[cfg(not(unix))]
    {
        let mut perms = meta.permissions();
        if perms.readonly() {
            // WHY: Non-Unix platforms use `set_readonly(false)` to clear the read-only attribute.
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            std::fs::set_permissions(path, perms)?;
        }
    }
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            make_subtree_writable(&entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn remove_path_force(path: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let remove_once = || {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            std::fs::remove_file(path)
        } else {
            std::fs::remove_dir_all(path)
        }
    };
    match remove_once() {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            if let Some(parent) = path.parent() {
                let _ = ensure_dir_writable(parent);
            }
            make_subtree_writable(path)?;
            match remove_once() {
                Ok(()) => Ok(()),
                Err(e2) if e2.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e2) => Err(e2),
            }
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn remove(app_data_dir: &Path, session_id: &str) {
    [scratch, codex_home]
        .map(|dir| dir(app_data_dir, session_id))
        .iter()
        .for_each(|dir| match remove_path_force(dir) {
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
    let codex_root = app_data_dir.join(CODEX_HOME);
    let Ok(entries) = std::fs::read_dir(&codex_root) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        match db.session_exists(&id) {
            Ok(false) => {
                let path = entry.path();
                if let Err(e) = remove_path_force(&path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!("{} was not removed: {e}", path.display());
                }
            }
            Ok(true) => {}
            Err(e) => tracing::warn!("Could not check session {id} while pruning codex dirs: {e}"),
        }
    }
}
