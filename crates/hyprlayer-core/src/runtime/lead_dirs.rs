//! The directories a Lead's session owns under the app's data directory.

use std::path::{Path, PathBuf};

use crate::store::Db;

const SCRATCH: &str = "lead-scratch";
const CODEX_HOME: &str = "codex-lead";

pub(crate) fn scratch(app_data_dir: &Path, session_id: &str) -> PathBuf {
    app_data_dir.join(SCRATCH).join(session_id)
}

pub(crate) fn codex_home(app_data_dir: &Path, session_id: &str) -> PathBuf {
    app_data_dir.join(CODEX_HOME).join(session_id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Harness;
    use crate::pipeline::Stage;
    use crate::store::{FieldOp, NewSession, NewWorkstream, SessionRowMutation, WorktreeMode};

    #[test]
    fn a_prune_removes_only_archived_and_unresumable_leads() {
        let root = tempfile::tempdir().unwrap();
        let db = Db::open_in_memory().unwrap();
        let workstream = db
            .insert_workstream(NewWorkstream {
                project_path: "/repo".into(),
                title: "t".into(),
                slug: "t-1".into(),
                branch: "b".into(),
                worktree_path: "/wt".into(),
                base_branch: "origin/main".into(),
                worktree_mode: WorktreeMode::Inplace,
            })
            .unwrap()
            .id;
        let ids = ["running", "archived", "failed", "exited", "unknown"];
        for id in ids {
            for dir in [scratch(root.path(), id), codex_home(root.path(), id)] {
                std::fs::create_dir_all(dir).unwrap();
            }
        }
        for id in &ids[..4] {
            db.insert_session(NewSession {
                id: (*id).into(),
                workstream_id: workstream.clone(),
                stage: Stage::General,
                harness: Harness::Codex,
                cwd: "/wt".into(),
                first_input: None,
            })
            .unwrap();
            db.mark_session_lead(id).unwrap();
        }
        db.set_session_archived("archived", true).unwrap();
        db.append_failed_start("failed", None, "no codex").unwrap();
        let started = SessionRowMutation {
            provider_session_id: FieldOp::Set("thread".into()),
            ..Default::default()
        };
        db.apply_session_event("exited", 0, "init", "{}", started)
            .unwrap();
        db.settle_session("exited").unwrap();

        prune(root.path(), &db);

        let kept: Vec<&str> = ids
            .into_iter()
            .filter(|id| scratch(root.path(), id).exists() && codex_home(root.path(), id).exists())
            .collect();
        assert_eq!(kept, ["running", "exited", "unknown"]);
    }
}
