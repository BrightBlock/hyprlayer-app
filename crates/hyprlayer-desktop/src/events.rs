//! Which cached reads a runtime event invalidates; the table `src/lib/events.ts` encodes in its listeners.

use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::DocStateChange;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Topic {
    Bootstrap,
    Workstreams,
    ActiveSessions,
    LeadQueue,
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
}

pub fn topics_for(event: &RuntimeEvent) -> &'static [Topic] {
    use RuntimeEvent as E;
    match event {
        E::ConfigChanged | E::ProjectsChanged => &[Topic::Bootstrap],
        E::BinariesChanged => &[Topic::Bootstrap, Topic::Binaries],
        E::WorkstreamsChanged { .. } | E::WorkstreamBranchChanged { .. } => &[Topic::Workstreams],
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
        // A read toggle leaves the bytes alone.
        E::ThoughtsIndexUpdated { .. }
        | E::DocStateChanged {
            change: DocStateChange::Agent,
            ..
        } => &[Topic::Docs, Topic::DocLists],
        E::DocStateChanged { .. } => &[Topic::DocLists],
        // Tauri patches the sessions' goal briefs in place; this re-reads them.
        E::GoalChanged { .. } => &[Topic::Goals, Topic::ActiveSessions],
        E::ScriptRunChanged { .. } => &[Topic::Scripts],
        E::AccountChanged => &[Topic::Account],
        E::SettingsChanged => &[Topic::Settings],
        _ => &[],
    }
}
