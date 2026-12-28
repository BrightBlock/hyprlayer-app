//! Which cached reads a runtime event invalidates; the table `src/lib/events.ts` encodes in its listeners.

use hyprlayer_core::ScriptKind;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::DocStateChange;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Topic {
    Bootstrap,
    Workstreams,
    Worktree,
    ActiveSessions,
    LeadQueue,
    LeadThreads,
    Docs,
    /// The Library's lists and counts, which a read toggle changes too.
    DocLists,
    Goals,
    /// Detected binaries, and the probes and CLI state that follow them.
    Binaries,
    /// A script's runtime and kept output.
    Scripts,
    /// A workstream's session rows (`list_sessions`).
    Sessions,
    PtyAgents,
    Account,
    /// App settings, which bootstrap reads carry too.
    Settings,
    SessionContext,
    MergeLine,
}

pub fn topics_for(event: &RuntimeEvent) -> &'static [Topic] {
    use RuntimeEvent as E;
    match event {
        E::ConfigChanged | E::ProjectsChanged => &[Topic::Bootstrap],
        E::BinariesChanged => &[Topic::Bootstrap, Topic::Binaries],
        E::WorkstreamsChanged { .. } | E::WorkstreamBranchChanged { .. } => &[Topic::Workstreams],
        E::WorktreeChanged { .. } => &[Topic::Worktree],
        // CI churn would recompute git status for every worktree; only an observed change re-reads the lists.
        E::PrStatusChanged {
            observed_pr_changed: true,
            ..
        } => &[Topic::Workstreams],
        E::SessionLifecycle { .. } | E::SessionWorking { .. } => {
            &[Topic::ActiveSessions, Topic::Sessions]
        }
        E::PtyAgentChanged { .. } => &[Topic::PtyAgents],
        E::LeadQueueChanged { .. } => &[Topic::LeadQueue],
        E::LeadThreadsChanged { .. } => &[Topic::LeadThreads],
        // A read toggle leaves the bytes alone.
        E::ThoughtsIndexUpdated { .. }
        | E::DocStateChanged {
            change: DocStateChange::Agent,
            ..
        } => &[Topic::Docs, Topic::DocLists],
        E::DocStateChanged { .. } => &[Topic::DocLists],
        E::GoalChanged { .. } => &[Topic::Goals, Topic::ActiveSessions],
        E::ScriptRunChanged { .. } => &[Topic::Scripts],
        E::AccountChanged => &[Topic::Account],
        E::SettingsChanged => &[Topic::Settings],
        E::SessionGlance { .. } => &[Topic::SessionContext],
        E::MergeLineChanged { .. } => &[Topic::MergeLine],
        _ => &[],
    }
}

/// Scope predicate matching events for one workstream; events without a workstream id pass through.
pub fn for_workstream(ws: impl Into<String>) -> impl Fn(&RuntimeEvent) -> bool {
    let ws = ws.into();
    move |event| match event {
        RuntimeEvent::WorkstreamArchiving { workstream_id, .. }
        | RuntimeEvent::PrStatusChanged { workstream_id, .. }
        | RuntimeEvent::WorktreeChanged { workstream_id }
        | RuntimeEvent::ReviewChanged { workstream_id }
        | RuntimeEvent::WorkstreamBranchChanged { workstream_id, .. }
        | RuntimeEvent::SessionLifecycle { workstream_id, .. }
        | RuntimeEvent::SessionRevised { workstream_id, .. }
        | RuntimeEvent::SessionReset { workstream_id, .. }
        | RuntimeEvent::SessionWorking { workstream_id, .. }
        | RuntimeEvent::ScriptRunChanged { workstream_id, .. }
        | RuntimeEvent::GoalChanged { workstream_id, .. }
        | RuntimeEvent::PtyAgentChanged { workstream_id, .. } => workstream_id == &ws,
        _ => true,
    }
}

/// Scope predicate matching `ScriptRunChanged` events for one `(workstream_id, kind)`.
pub fn for_script(ws: impl Into<String>, kind: ScriptKind) -> impl Fn(&RuntimeEvent) -> bool {
    let ws = ws.into();
    move |event| match event {
        RuntimeEvent::ScriptRunChanged {
            workstream_id,
            kind: k,
            ..
        } => workstream_id == &ws && *k == kind,
        _ => true,
    }
}

/// Scope predicate matching events for one project path; global events pass through.
pub fn for_project(path: impl Into<String>) -> impl Fn(&RuntimeEvent) -> bool {
    let path = path.into();
    move |event| match event {
        RuntimeEvent::WorkstreamsChanged { project_path }
        | RuntimeEvent::WorkstreamArchiving { project_path, .. }
        | RuntimeEvent::LeadQueueChanged { project_path }
        | RuntimeEvent::MergeLineChanged { project_path, .. } => project_path == &path,
        RuntimeEvent::LeadThreadsChanged { project_paths, .. } => project_paths.contains(&path),
        _ => true,
    }
}

pub fn for_lead_thread(thread: impl Into<String>) -> impl Fn(&RuntimeEvent) -> bool {
    let thread = thread.into();
    move |event| match event {
        RuntimeEvent::LeadThreadsChanged { thread_id, .. } => thread_id == &thread,
        _ => true,
    }
}

/// Scope predicate matching `GoalChanged` events for one goal id; non-goal events pass through.
pub fn for_goal(goal: impl Into<String>) -> impl Fn(&RuntimeEvent) -> bool {
    let goal = goal.into();
    move |event| match event {
        RuntimeEvent::GoalChanged { goal_id, .. } => goal_id == &goal,
        _ => true,
    }
}

pub fn for_session_context(session: impl Into<String>) -> impl Fn(&RuntimeEvent) -> bool {
    let session = session.into();
    move |event| match event {
        RuntimeEvent::SessionGlance { session_id, .. } => session_id == &session,
        _ => true,
    }
}

/// Scope predicate matching document events touching `id` (or full-index updates with empty `ids`).
pub fn for_doc(id: impl Into<String>) -> impl Fn(&RuntimeEvent) -> bool {
    let id = id.into();
    move |event| match event {
        RuntimeEvent::ThoughtsIndexUpdated { ids, .. }
        | RuntimeEvent::DocStateChanged { ids, .. } => {
            ids.is_empty() || ids.iter().any(|d| d == &id)
        }
        _ => true,
    }
}
