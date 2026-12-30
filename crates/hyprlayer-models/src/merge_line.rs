use serde::{Deserialize, Serialize};

use crate::workstream::MergeMethod;

vocabulary!(MergeHold, unknown reads as Offline, {
    GhMissing = "gh_missing",
    GhSignedOut = "gh_signed_out",
    RateLimited = "rate_limited",
    Offline = "offline",
    DiskFull = "disk_full",
    OtherServer = "other_server",
    NoRemote = "no_remote",
});

vocabulary!(MergeStop, unknown reads as TargetChanged, {
    TargetChanged = "target_changed",
    TargetFails = "target_fails",
    CheckBroken = "check_broken",
    GithubQueue = "github_queue",
    CheckChanged = "check_changed",
});

impl MergeStop {
    pub fn label(self, target: &str) -> String {
        match self {
            Self::TargetChanged => format!("{target} changed"),
            Self::TargetFails => format!("{target} fails its check"),
            Self::CheckBroken => "Check can't run".to_string(),
            Self::GithubQueue => "GitHub's merge queue is on".to_string(),
            Self::CheckChanged => "Check changed".to_string(),
        }
    }
}

vocabulary!(MergeBlock, unknown reads as Refused, {
    NeedsReview = "needs_review",
    ChecksFailing = "checks_failing",
    Draft = "draft",
    Behind = "behind",
    WrongBase = "wrong_base",
    Refused = "refused",
});

vocabulary!(MergeRefusal, unknown reads as NotOpen, {
    NoPr = "no_pr",
    NotOpen = "not_open",
    Draft = "draft",
    NotInLine = "not_in_line",
    BaseNotInLine = "base_not_in_line",
    AboveBase = "above_base",
    UnderTest = "under_test",
    Merging = "merging",
    ApprovalOutdated = "approval_outdated",
    GithubQueue = "github_queue",
    UserOnly = "user_only",
    OtherRepository = "other_repository",
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeParty {
    pub pr_number: u32,
    pub workstream_id: Option<String>,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum MergeEntryState {
    Waiting {
        place: u32,
    },
    Checking {
        since: f64,
    },
    NeedsOk {
        since: f64,
    },
    Merging {
        since: f64,
    },
    Merged {
        at: f64,
    },
    Failed {
        check: String,
        output_tail: String,
        since: f64,
    },
    Conflict {
        with: Option<MergeParty>,
        files: Vec<String>,
        since: f64,
    },
    WaitsForBase {
        base: MergeParty,
        since: f64,
    },
    Blocked {
        block: MergeBlock,
        detail: String,
        since: f64,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum MergePlace {
    Back,
    Next,
    After { workstream_id: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergePlaces {
    pub next: bool,
    pub after: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeEntry {
    pub workstream_id: String,
    pub title: String,
    pub pr_number: u32,
    pub pr_url: String,
    pub method: MergeMethod,
    pub state: MergeEntryState,
    pub group_id: Option<String>,
    pub stacked_on: Option<MergeParty>,
    pub places: MergePlaces,
    pub agent_fixing_since: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub github_checks_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<MergeEntryState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MergeApproval(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeGroup {
    pub id: String,
    pub workstream_ids: Vec<String>,
    pub needs_ok: Option<MergeApproval>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum MergeLineState {
    Running,
    CheckingTarget {
        since: f64,
    },
    Held {
        hold: MergeHold,
        detail: String,
        retry_at: Option<f64>,
    },
    Stopped {
        stop: MergeStop,
        detail: String,
        since: f64,
        #[serde(default)]
        approval: Option<MergeApproval>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeLine {
    pub project_path: String,
    pub target: String,
    pub state: MergeLineState,
    pub groups: Vec<MergeGroup>,
    pub in_line: Vec<MergeEntry>,
    pub out: Vec<MergeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeJoinPreview {
    pub target: String,
    pub method: MergeMethod,
    pub places: MergePlaces,
    pub refusal: Option<MergeRefusal>,
}
