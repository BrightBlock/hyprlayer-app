//! `signals.ts`'s first-run task: the workstream and agent the Lead made for it, and the signals
//! that wait on them.

use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{LeadView, Workstream};
use hyprlayer_server::rpc::WorkstreamView;

/// Server clocks stamp `created_at`; the app's clock stamps the send. A remote host can run behind.
pub const CLOCK_SKEW_MS: f64 = 120_000.0;

/// The Lead's child made after the send. A fast Lead can archive it before the step that waits
/// for it, so `candidates` include archived workstreams.
pub fn task_workstream<'a>(
    sent_at: f64,
    lead_workstream: Option<&str>,
    candidates: impl IntoIterator<Item = &'a Workstream>,
    exclude: &[String],
) -> Option<String> {
    let lead = lead_workstream?;
    candidates
        .into_iter()
        .filter(|w| {
            w.id != lead
                && !exclude.contains(&w.id)
                && w.parent_workstream_id.as_deref() == Some(lead)
                && w.created_at >= sent_at - CLOCK_SKEW_MS
        })
        .min_by(|a, b| a.created_at.total_cmp(&b.created_at))
        .map(|w| w.id.clone())
}

/// The Lead's newest child session started after the send, in whichever workstream it runs.
pub fn task_agent<'a>(
    sent_at: f64,
    lead_session: Option<&str>,
    sessions: &'a [ActiveSession],
) -> Option<&'a ActiveSession> {
    let lead = lead_session?;
    sessions
        .iter()
        .filter(|a| {
            a.session.parent_session_id.as_deref() == Some(lead)
                && a.session.started_at >= sent_at - CLOCK_SKEW_MS
        })
        .max_by(|a, b| a.session.started_at.total_cmp(&b.session.started_at))
}

/// The tour's task workstream once known, else one the Lead drives, or one that appeared in the
/// project, that the step's baseline didn't have.
pub fn agent_spawned(
    baseline: &[String],
    lead: Option<&LeadView>,
    workstreams: &[WorkstreamView],
    tour_workstream: Option<&str>,
) -> Option<String> {
    let own = lead.and_then(|l| l.workstream_id.as_deref());
    let new = |id: &String| Some(id.as_str()) != own && !baseline.contains(id);
    tour_workstream
        .map(str::to_string)
        .or_else(|| lead.and_then(|l| l.driving.iter().find(|id| new(id)).cloned()))
        .or_else(|| {
            workstreams
                .iter()
                .map(|w| &w.item.id)
                .find(|id| new(id))
                .cloned()
        })
}

/// The Lead's question was answered, or the tour's workstream left the list because it was archived.
pub fn lead_answered(
    asked: bool,
    asking: bool,
    tour_workstream: Option<&str>,
    workstreams: Option<&[WorkstreamView]>,
) -> bool {
    let gone = tour_workstream
        .zip(workstreams)
        .is_some_and(|(id, list)| !list.iter().any(|w| w.item.id == id));
    (asked && !asking) || gone
}
