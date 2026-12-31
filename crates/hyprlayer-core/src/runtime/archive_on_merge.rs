use std::collections::{HashMap, HashSet};
use std::path::Path;

use hyprlayer_models::{GoalStatus, PtyAgentState, SessionState, Workstream, WorkstreamStatus};

use crate::gitops;
use crate::pr::{PrState, PrStatus};
use crate::store::PendingMergeArchive;

use super::HyprlayerRuntime;
use super::pr_watcher::Tracked;
use super::scripts::StartedBy;
use super::sessions::goal_loop::is_idle;
use super::workstreams::ArchiveWorkstreamRequest;

type MergeKey = (String, u32, String);

pub(crate) struct MergeArchiver {
    was_enabled: Option<bool>,
    saw_not_merged: HashSet<String>,
    attempted: HashMap<String, MergeKey>,
    has_pending: bool,
}

impl Default for MergeArchiver {
    fn default() -> Self {
        Self {
            was_enabled: None,
            saw_not_merged: HashSet::new(),
            attempted: HashMap::new(),
            has_pending: true,
        }
    }
}

impl MergeArchiver {
    pub(crate) fn has_pending(&self) -> bool {
        self.has_pending
    }

    pub(crate) fn note_wake(&mut self) {
        self.has_pending = true;
    }

    pub(crate) async fn sync_setting(
        &mut self,
        rt: &HyprlayerRuntime,
        tracked: &HashMap<String, Tracked>,
    ) {
        let enabled = rt.settings.get().await.git.archive_on_merge;
        match (self.was_enabled, enabled) {
            (Some(false), true) => {
                self.saw_not_merged.extend(
                    tracked
                        .iter()
                        .filter(|(_, t)| !t.is_merged())
                        .map(|(id, _)| id.clone()),
                );
            }
            (_, false) => {
                self.saw_not_merged.clear();
                self.has_pending = false;
                let db = rt.db.clone();
                let _ =
                    tokio::task::spawn_blocking(move || db.clear_all_archive_on_merge_pending())
                        .await;
            }
            _ => {}
        }
        self.was_enabled = Some(enabled);
    }

    pub(crate) fn note_not_merged(&mut self, id: &str) {
        if self.was_enabled == Some(true) {
            self.saw_not_merged.insert(id.to_string());
        }
    }

    pub(crate) async fn on_poll_merged(
        &mut self,
        rt: &HyprlayerRuntime,
        item: &Workstream,
        pr_ref: &str,
        status: &PrStatus,
        was_merged: bool,
    ) {
        let git = rt.settings.get().await.git;
        if !git.archive_on_merge || was_merged || !eligible_static(item) {
            return;
        }
        let live_transition = self.saw_not_merged.remove(&item.id);
        if !live_transition && !merged_after_enable(item, status, git.archive_on_merge_since) {
            return;
        }
        let pending = PendingMergeArchive {
            pr_ref: pr_ref.to_string(),
            number: status.number,
            head_ref_oid: status.head_ref_oid.clone(),
        };
        self.try_or_defer(rt, item, pending).await;
    }

    pub(crate) async fn drain_pending(&mut self, rt: &HyprlayerRuntime) {
        if !rt.settings.get().await.git.archive_on_merge {
            self.has_pending = false;
            return;
        }
        let db = rt.db.clone();
        let rows =
            match tokio::task::spawn_blocking(move || db.list_archive_on_merge_pending()).await {
                Ok(Ok(rows)) => rows,
                Ok(Err(e)) => {
                    tracing::warn!("archive on merge: reading pending workstreams failed: {e}");
                    return;
                }
                Err(e) => {
                    tracing::warn!("archive on merge: read task join error: {e}");
                    return;
                }
            };
        let mut still_pending = false;
        for (item, pending) in rows {
            if self.try_or_defer(rt, &item, pending).await {
                still_pending = true;
            }
        }
        self.has_pending = still_pending;
    }

    async fn try_or_defer(
        &mut self,
        rt: &HyprlayerRuntime,
        item: &Workstream,
        pending: PendingMergeArchive,
    ) -> bool {
        let key = (
            pending.pr_ref.clone(),
            pending.number,
            pending.head_ref_oid.clone(),
        );
        if self.attempted.get(&item.id) == Some(&key) {
            clear_pending(rt, &item.id).await;
            return false;
        }
        if !eligible_workstream(rt, item).await {
            clear_pending(rt, &item.id).await;
            return false;
        }
        if workstream_busy(rt, &item.id).await {
            set_pending(rt, &item.id, &pending).await;
            self.has_pending = true;
            return true;
        }
        let clean = check_clean_and_merged(item, &pending).await;
        if !clean {
            clear_pending(rt, &item.id).await;
            self.attempted.insert(item.id.clone(), key);
            tracing::info!(
                "archive on merge: leaving {} active (uncommitted changes or commits outside PR #{})",
                item.id,
                pending.number
            );
            return false;
        }
        self.attempted.insert(item.id.clone(), key);
        clear_pending(rt, &item.id).await;
        let request = ArchiveWorkstreamRequest {
            id: item.id.clone(),
            skip_scripts: false,
        };
        if let Err(e) = rt.workstreams().archive_by(request, StartedBy::Other).await {
            tracing::warn!(
                "archive on merge: archiving {} after PR #{} merged failed: {e}",
                item.id,
                pending.number
            );
        }
        false
    }
}

pub(crate) async fn queue_observed_merge(
    rt: &HyprlayerRuntime,
    item: &Workstream,
    pr_ref: &str,
    status: &PrStatus,
    was_merged: bool,
    live_transition: bool,
) {
    if status.state != PrState::Merged || was_merged || !eligible_static(item) {
        return;
    }
    let git = rt.settings.get().await.git;
    if !git.archive_on_merge {
        return;
    }
    if !live_transition && !merged_after_enable(item, status, git.archive_on_merge_since) {
        return;
    }
    let pending = PendingMergeArchive {
        pr_ref: pr_ref.to_string(),
        number: status.number,
        head_ref_oid: status.head_ref_oid.clone(),
    };
    set_pending(rt, &item.id, &pending).await;
    rt.watchers.archive_wake.notify_one();
}

fn eligible_static(item: &Workstream) -> bool {
    item.status == WorkstreamStatus::Active && item.app_owns_worktree() && !item.lead
}

fn merged_after_enable(item: &Workstream, status: &PrStatus, since: Option<f64>) -> bool {
    let Some(enabled_at) = since else {
        return true;
    };
    if item.created_at >= enabled_at {
        return true;
    }
    status.merged_at.is_none_or(|merged| merged >= enabled_at)
}

async fn eligible_workstream(rt: &HyprlayerRuntime, item: &Workstream) -> bool {
    if !eligible_static(item) {
        return false;
    }
    let db = rt.db.clone();
    let id = item.id.clone();
    match tokio::task::spawn_blocking(move || db.list_sessions(&id)).await {
        Ok(Ok(sessions)) => !sessions.iter().any(|s| s.lead),
        _ => false,
    }
}

async fn workstream_busy(rt: &HyprlayerRuntime, id: &str) -> bool {
    let pty_busy = rt
        .pty_agents
        .list(Some(id))
        .iter()
        .any(|a| !matches!(a.state, PtyAgentState::Idle | PtyAgentState::Exited));
    if pty_busy {
        return true;
    }
    let (db, wid) = (rt.db.clone(), id.to_string());
    let (sessions, goals) = match tokio::task::spawn_blocking(move || {
        let sessions = db.list_sessions(&wid)?;
        let goals = db.list_goals(Some(&wid), true)?;
        Ok::<_, crate::error::CoreError>((sessions, goals))
    })
    .await
    {
        Ok(Ok(pair)) => pair,
        _ => return true,
    };
    if goals.iter().any(|g| g.status == GoalStatus::Running) {
        return true;
    }
    let sessions_svc = rt.sessions();
    for session in sessions {
        if session.working {
            return true;
        }
        if !sessions_svc.is_live(&session.id).await {
            continue;
        }
        if !is_idle(&rt.session_actors, &session.id).await
            || matches!(
                session.state,
                SessionState::Starting
                    | SessionState::AwaitingPermission
                    | SessionState::AwaitingQuestion
            )
            || sessions_svc
                .background_pending(&session.id)
                .await
                .unwrap_or(true)
        {
            return true;
        }
    }
    false
}

async fn check_clean_and_merged(item: &Workstream, pending: &PendingMergeArchive) -> bool {
    let worktree = item.worktree_path.clone();
    let expected_branch = item.pr_number.is_none().then(|| pending.pr_ref.clone());
    let base_branch = item.base_branch.clone();
    let head_oid = pending.head_ref_oid.clone();
    tokio::task::spawn_blocking(move || {
        gitops::worktree_clean_and_merged(
            Path::new(&worktree),
            expected_branch.as_deref(),
            &base_branch,
            &head_oid,
        )
    })
    .await
    .unwrap_or(false)
}

async fn set_pending(rt: &HyprlayerRuntime, id: &str, pending: &PendingMergeArchive) {
    let (db, wid, pending) = (rt.db.clone(), id.to_string(), pending.clone());
    if let Ok(Err(e)) =
        tokio::task::spawn_blocking(move || db.set_archive_on_merge_pending(&wid, Some(&pending)))
            .await
    {
        tracing::warn!("archive on merge: saving pending state for {id} failed: {e}");
    }
}

async fn clear_pending(rt: &HyprlayerRuntime, id: &str) {
    let (db, wid) = (rt.db.clone(), id.to_string());
    if let Ok(Err(e)) =
        tokio::task::spawn_blocking(move || db.set_archive_on_merge_pending(&wid, None)).await
    {
        tracing::warn!("archive on merge: clearing pending state for {id} failed: {e}");
    }
}
