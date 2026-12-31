use std::collections::HashMap;

use hyprlayer_models::MergeLine;

use crate::error::{CoreError, Result};
use crate::runtime::HyprlayerRuntime;
use crate::store::now_ms;
use crate::watch::{WatchBuild, WatchInput, WatchProjectInput, WatchSessionInput, build_snapshot};

pub struct WatchService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn watch(&self) -> WatchService<'_> {
        WatchService { runtime: self }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(join_err) => Err(CoreError::Io(std::io::Error::other(join_err.to_string()))),
    }
}

impl WatchService<'_> {
    pub async fn snapshot(
        &self,
        server_version: String,
        started_at: f64,
        attended: bool,
    ) -> Result<WatchBuild> {
        if self.runtime.coordinator.is_stopped() {
            return Err(CoreError::RuntimeStopped);
        }
        let live_ids = self.runtime.session_registry.live_ids().await;
        let db = self.runtime.db.clone();
        let store = blocking(move || db.watch_store_data(&live_ids)).await?;

        let mut merge_lines: HashMap<String, Vec<MergeLine>> =
            HashMap::with_capacity(store.merge_line_projects.len());
        for path in &store.merge_line_projects {
            merge_lines.insert(path.clone(), self.runtime.merge_lines().list(path).await?);
        }

        let actors = &self.runtime.session_actors;
        let sessions = store
            .active_sessions
            .into_iter()
            .map(|(mut session, meta, open_ask)| {
                let glance = actors.glance(&session.id);
                let turn_started_at = glance.as_ref().and_then(|g| g.turn_started_at);
                // WHY: matches `list_active` so a cut turn waiting on its next message still reads as working.
                session.working |= turn_started_at.is_some();
                WatchSessionInput {
                    session,
                    workstream_title: meta.title,
                    project_path: meta.project_path,
                    turn_started_at,
                    open_ask,
                }
            })
            .collect();

        let pty_agents = self.runtime.pty_agents.watch_entries();
        let notify = self.runtime.settings.get().await.notifications.enabled;

        let mut queues = store.queues;
        let mut sitting_leads = store.sitting_leads;
        let last_active_at = store.last_active_at;
        let projects = store
            .projects
            .into_iter()
            .map(|p| WatchProjectInput {
                last_active_at: last_active_at.get(&p.path).copied(),
                sitting_lead: sitting_leads.remove(&p.path),
                queue: queues.remove(&p.path).unwrap_or_default(),
                merge_lines: merge_lines.remove(&p.path).unwrap_or_default(),
                path: p.path,
                name: p.name,
            })
            .collect();

        Ok(build_snapshot(WatchInput {
            server_version,
            server_now: now_ms(),
            started_at,
            attended,
            notify,
            projects,
            workstreams: store.workstreams,
            sessions,
            pty_agents,
        }))
    }
}
