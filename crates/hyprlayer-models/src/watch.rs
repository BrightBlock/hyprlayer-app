use serde::{Deserialize, Deserializer, Serialize};

use crate::agent::Stage;
use crate::agent_control::{HostStats, NoticeAbout};

pub const WATCH_FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WatchLine {
    Snapshot(WatchSnapshot),
    Stats(HostStats),
    Down {
        reason: WatchDown,
    },
    // WHY: a newer server may emit a line kind this reader does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WatchDown {
    NotRunning,
    TooOld,
    Refused,
    // WHY: a newer binary may emit a down reason this reader does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WatchNeedKind {
    Question,
    Permission,
    GoalWaiting,
    GoalPaused,
    MergeOk,
    MergeStopped,
    MergeFailed,
    MergeConflict,
    // WHY: a newer server may emit a need kind this reader does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchQueueState {
    Queued,
    Running,
    Stopped,
    // WHY: a newer server may emit a queue state this reader does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WatchHeadline {
    Need {
        need_kind: WatchNeedKind,
        title: String,
        #[serde(default)]
        since: Option<f64>,
    },
    Running {
        title: String,
        #[serde(default, deserialize_with = "deserialize_optional_stage")]
        stage: Option<Stage>,
        #[serde(default)]
        lead: bool,
        #[serde(default)]
        since: Option<f64>,
    },
    // WHY: a newer server may emit a headline kind this reader does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchSnapshot {
    pub format: u32,
    pub server_version: String,
    pub server_now: f64,
    pub started_at: f64,
    pub attended: bool,
    pub notify: bool,
    #[serde(default)]
    pub total_projects: u32,
    #[serde(default)]
    pub projects: Vec<WatchProject>,
}

impl WatchSnapshot {
    pub fn same_state(&self, other: &Self) -> bool {
        self.format == other.format
            && self.server_version == other.server_version
            && self.started_at == other.started_at
            && self.attended == other.attended
            && self.notify == other.notify
            && self.total_projects == other.total_projects
            && self.projects == other.projects
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchProject {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub last_active_at: Option<f64>,
    #[serde(default)]
    pub headline: Option<WatchHeadline>,
    #[serde(default)]
    pub needs: Vec<WatchNeed>,
    #[serde(default)]
    pub running: Vec<WatchRun>,
    #[serde(default)]
    pub queue: WatchQueue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchNeed {
    pub id: String,
    pub kind: WatchNeedKind,
    pub title: String,
    #[serde(default)]
    pub since: Option<f64>,
    #[serde(default)]
    pub workstream_id: Option<String>,
    pub target: NoticeAbout,
}

fn deserialize_optional_stage<'de, D>(deserializer: D) -> Result<Option<Stage>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .as_deref()
        .and_then(Stage::try_parse))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchRun {
    pub id: String,
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_optional_stage")]
    pub stage: Option<Stage>,
    #[serde(default)]
    pub lead: bool,
    #[serde(default)]
    pub since: Option<f64>,
    #[serde(default)]
    pub workstream_id: Option<String>,
    pub target: NoticeAbout,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchQueue {
    #[serde(default)]
    pub planned: u32,
    #[serde(default)]
    pub merging: u32,
    #[serde(default)]
    pub stopped: bool,
    #[serde(default)]
    pub front: Option<WatchQueueFront>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchQueueFront {
    pub title: String,
    pub state: WatchQueueState,
}
