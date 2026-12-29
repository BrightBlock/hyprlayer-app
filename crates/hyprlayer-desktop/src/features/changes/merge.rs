//! `PrStatusBar`'s merge rules: whether Merge is offered, as Merge or Auto-merge, and why not.

use hyprlayer_core::pr::{ChecksState, MergeMethod, MergeState, PrState, PrStatus, ReviewDecision};

pub const METHODS: [(MergeMethod, &str, &str); 3] = [
    (MergeMethod::Squash, "squash", "Squash and merge"),
    (MergeMethod::Merge, "merge", "Create a merge commit"),
    (MergeMethod::Rebase, "rebase", "Rebase and merge"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Merge {
    pub can: bool,
    /// Auto-merge: GitHub merges once the checks or the review land.
    pub queues: bool,
    /// The button's title, and the line under a disabled Merge.
    pub reason: String,
}

impl Merge {
    pub fn label(&self) -> &'static str {
        match self.queues {
            true => "Auto-merge",
            false => "Merge",
        }
    }
}

/// `PrStatusBar`'s `canMerge`, `queuesAuto` and `mergeTitle`.
pub fn merge(pr: &PrStatus, automerge: bool, pending: bool, merge_line: bool) -> Merge {
    let review_required = pr.review_decision == Some(ReviewDecision::ReviewRequired);
    let changes_requested = pr.review_decision == Some(ReviewDecision::ChangesRequested);
    let checks = pr.checks.state;
    let checks_ok = matches!(checks, ChecksState::Passing | ChecksState::None);
    let direct_ok = checks_ok
        && !review_required
        && !changes_requested
        && pr.merge_state != MergeState::Blocked;
    let wait_for_ready = automerge
        && checks != ChecksState::Failing
        && (checks == ChecksState::Pending || review_required);
    let queue_waits_checks =
        merge_line && checks == ChecksState::Pending && !review_required && !changes_requested;
    let queues = !merge_line && wait_for_ready;
    let mergeable = !pr.is_draft
        && !matches!(
            pr.merge_state,
            MergeState::Dirty | MergeState::Unknown | MergeState::Draft
        )
        && (merge_line || pr.merge_state != MergeState::Behind);
    let can = pr.state == PrState::Open
        && mergeable
        && (direct_ok || wait_for_ready || queue_waits_checks)
        && !pending;
    let base = match pr.base_ref_name.as_str() {
        "" => "the base branch",
        b => b,
    };
    let reason = match () {
        _ if pr.is_draft || pr.merge_state == MergeState::Draft => {
            "Draft PRs can't be merged. Mark it ready for review on GitHub".into()
        }
        _ if pr.merge_state == MergeState::Dirty => {
            format!("Merge conflicts with {base}. Resolve them before merging")
        }
        _ if !merge_line && pr.merge_state == MergeState::Behind => {
            format!("This branch is behind {base}. Update it before merging")
        }
        _ if pr.merge_state == MergeState::Unknown => {
            "GitHub is still computing whether this can merge".into()
        }
        _ if queues => "Queue auto-merge. GitHub merges once requirements are met".into(),
        _ if merge_line && (wait_for_ready || queue_waits_checks) => {
            "Put in the merge queue. Merges once requirements are met".into()
        }
        _ if merge_line && can => "Put this pull request in the merge queue".into(),
        _ if can => "Merge this pull request".into(),
        _ if checks == ChecksState::Pending => "Waiting for checks to finish".into(),
        _ if checks == ChecksState::Failing => "Fix the failing checks before merging".into(),
        _ if review_required => "Waiting for a required review before this can merge".into(),
        _ if changes_requested => {
            "A reviewer requested changes. Address them before merging".into()
        }
        _ if pr.merge_state == MergeState::Blocked => {
            "GitHub reports the merge is blocked by branch protection".into()
        }
        _ => "Merge unavailable".into(),
    };
    Merge {
        can,
        queues,
        reason,
    }
}
