use hyprlayer_models::{
    MergeEntry, MergeEntryState, MergeGroup, MergeLine, MergeLineState, MergeParty,
};

use crate::merge_line::{Entry, Line, Owe, Party, Phase, Status};
use crate::store::Workstream;

fn title<'a>(workstreams: &'a [Workstream], id: Option<&str>, fallback: &'a str) -> String {
    id.and_then(|id| workstreams.iter().find(|w| w.id == id))
        .map_or(fallback, |w| w.title.as_str())
        .to_string()
}

fn party(party: &Party, workstreams: &[Workstream]) -> MergeParty {
    MergeParty {
        pr_number: party.pr,
        workstream_id: party.workstream_id.clone(),
        title: title(workstreams, party.workstream_id.as_deref(), &party.title),
    }
}

fn failure_state(status: &Status, workstreams: &[Workstream]) -> Option<MergeEntryState> {
    match status {
        Status::Failed { check, tail, since } => Some(MergeEntryState::Failed {
            check: check.clone(),
            output_tail: tail.clone(),
            since: *since,
        }),
        Status::Conflict { with, files, since } => Some(MergeEntryState::Conflict {
            with: with.as_ref().map(|p| party(p, workstreams)),
            files: files.clone(),
            since: *since,
        }),
        Status::Blocked {
            block,
            detail,
            since,
        } => Some(MergeEntryState::Blocked {
            block: *block,
            detail: detail.clone(),
            since: *since,
        }),
        _ => None,
    }
}

fn state(line: &Line, entry: &Entry, workstreams: &[Workstream]) -> MergeEntryState {
    if let Some(failure) = failure_state(&entry.status, workstreams) {
        return failure;
    }
    match &entry.status {
        Status::Waiting => waiting(line, entry),
        Status::Held { base, since } => MergeEntryState::WaitsForBase {
            base: party(base, workstreams),
            since: *since,
        },
        Status::Merged { at } => MergeEntryState::Merged { at: *at },
        Status::Failed { .. } | Status::Conflict { .. } | Status::Blocked { .. } => {
            unreachable!("handled by failure_state")
        }
    }
}

fn waiting(line: &Line, entry: &Entry) -> MergeEntryState {
    let phase = line
        .group
        .as_ref()
        .filter(|_| line.in_group(&entry.workstream_id))
        .map(|group| group.phase);
    match phase {
        Some(Phase::Testing { since }) => MergeEntryState::Checking { since },
        Some(Phase::Passed {
            since,
            wants_ok: true,
            ..
        }) => MergeEntryState::NeedsOk { since },
        Some(Phase::Passed { since, .. }) => MergeEntryState::Merging { since },
        None => match &line.ask {
            Some(ask) if ask.workstream_id == entry.workstream_id => {
                MergeEntryState::Merging { since: ask.since }
            }
            _ => MergeEntryState::Waiting {
                place: line
                    .entries
                    .iter()
                    .filter(|e| e.status == Status::Waiting)
                    .position(|e| e.workstream_id == entry.workstream_id)
                    .map_or(0, |at| at as u32 + 1),
            },
        },
    }
}

fn entry(line: &Line, entry: &Entry, workstreams: &[Workstream]) -> MergeEntry {
    let in_line = line.entry(&entry.workstream_id).is_some();
    let entry_state = state(line, entry, workstreams);
    let github_checks_pending =
        matches!(entry_state, MergeEntryState::Waiting { .. }) && entry.checks_pending;
    let last_failure = matches!(entry_state, MergeEntryState::Waiting { .. })
        .then(|| {
            entry
                .prior
                .as_ref()
                .and_then(|prior| failure_state(&prior.status, workstreams))
        })
        .flatten();
    MergeEntry {
        workstream_id: entry.workstream_id.clone(),
        title: title(workstreams, Some(&entry.workstream_id), &entry.title),
        pr_number: entry.pr,
        pr_url: entry.url.clone(),
        method: entry.method,
        state: entry_state,
        group_id: line
            .group
            .as_ref()
            .filter(|_| line.in_group(&entry.workstream_id))
            .map(|group| group.id.clone()),
        stacked_on: line.below(entry).map(|e| party(&e.party(), workstreams)),
        places: if in_line {
            line.places(entry)
        } else {
            Default::default()
        },
        agent_fixing_since: entry.note.agent_since,
        github_checks_pending,
        last_failure,
    }
}

fn running(line: &Line) -> MergeLineState {
    match (&line.hold, line.owe) {
        (Some(hold), _) => MergeLineState::Held {
            hold: hold.hold,
            detail: hold.detail.clone(),
            retry_at: hold.retry_at,
        },
        (None, Owe::CheckNow { since }) => MergeLineState::CheckingTarget { since },
        (None, _) => MergeLineState::Running,
    }
}

pub fn empty(project_path: String, target: String) -> MergeLine {
    MergeLine {
        project_path,
        target,
        state: MergeLineState::Running,
        groups: Vec::new(),
        in_line: Vec::new(),
        out: Vec::new(),
    }
}

pub fn line(line: &Line, workstreams: &[Workstream]) -> MergeLine {
    MergeLine {
        project_path: line.project_path.clone(),
        target: line.target.clone(),
        state: match &line.stop {
            Some(stop) => MergeLineState::Stopped {
                stop: stop.reason,
                detail: stop.detail.clone(),
                since: stop.since,
                approval: stop.shown.as_ref().map(|shown| shown.approval.clone()),
            },
            None => running(line),
        },
        groups: line
            .group
            .iter()
            .map(|group| MergeGroup {
                id: group.id.clone(),
                workstream_ids: group
                    .steps
                    .iter()
                    .map(|s| s.workstream_id.clone())
                    .collect(),
                needs_ok: matches!(group.phase, Phase::Passed { wants_ok: true, .. })
                    .then(|| group.approval()),
            })
            .collect(),
        in_line: line
            .entries
            .iter()
            .map(|e| entry(line, e, workstreams))
            .collect(),
        out: line
            .out
            .iter()
            .map(|e| entry(line, e, workstreams))
            .collect(),
    }
}
