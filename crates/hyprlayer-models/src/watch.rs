use serde::{Deserialize, Deserializer, Serialize};

use crate::agent::Stage;
use crate::agent_control::{HostStats, NoticeAbout};

pub const WATCH_FORMAT: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchStatsDisplay {
    #[serde(default)]
    pub header_summary: String,
    #[serde(default)]
    pub row_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_ratio: Option<f32>,
    #[serde(default)]
    pub cpu_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_ratio: Option<f32>,
    #[serde(default)]
    pub memory_label: String,
    #[serde(default)]
    pub load_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WatchLine {
    Snapshot(Box<WatchSnapshot>),
    Stats(HostStats),
    ServerStats {
        server_id: String,
        #[serde(flatten)]
        stats: HostStats,
        #[serde(default)]
        display: WatchStatsDisplay,
    },
    Down {
        reason: WatchDown,
    },
    // WHY: a newer server may emit a line kind this reader does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WatchServerState {
    Connecting,
    Connected,
    Offline,
    SignIn,
    UpdateNeeded,
    NotRunning,
    Refused,
    // WHY: a newer binary may emit a server state this reader does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WatchTargetKind {
    Session {
        session_id: String,
    },
    Terminal {
        terminal_id: String,
    },
    MergeQueue {
        project_path: String,
    },
    Workstream {
        workstream_id: String,
    },
    Queue {
        project_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queue_item_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workstream_id: Option<String>,
    },
    Server,
    // WHY: a newer binary may emit a click target kind this reader does not know yet.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchClickTarget {
    pub server_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<String>,
    pub target: WatchTargetKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchServer {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub local: bool,
    pub state: WatchServerState,
    #[serde(default)]
    pub state_label: String,
    #[serde(default)]
    pub trail: String,
    #[serde(default)]
    pub actionable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    #[serde(default)]
    pub attended: bool,
    #[serde(default)]
    pub notify: bool,
    #[serde(default)]
    pub total_projects: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click_target: Option<WatchClickTarget>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchRollup {
    #[serde(default)]
    pub collapsed_projects: u32,
    #[serde(default)]
    pub collapsed_needs: u32,
    #[serde(default)]
    pub collapsed_running: u32,
    #[serde(default)]
    pub collapsed_ready: u32,
    #[serde(default)]
    pub needs: u32,
    #[serde(default)]
    pub running: u32,
    #[serde(default)]
    pub ready: u32,
    #[serde(default)]
    pub planned: u32,
    #[serde(default)]
    pub merging: u32,
    #[serde(default)]
    pub queue_stopped: bool,
    #[serde(default)]
    pub any_server_connected: bool,
    #[serde(default)]
    pub hero_meta: String,
    #[serde(default)]
    pub needs_collapsed_note: String,
    #[serde(default)]
    pub needs_hidden_note: String,
    #[serde(default)]
    pub running_collapsed_note: String,
    #[serde(default)]
    pub running_hidden_note: String,
    #[serde(default)]
    pub ready_collapsed_note: String,
    #[serde(default)]
    pub ready_hidden_note: String,
    #[serde(default)]
    pub projects_collapsed_note: String,
    #[serde(default)]
    pub projects_hidden_note: String,
    #[serde(default)]
    pub queue_summary: String,
    #[serde(default)]
    pub servers_summary: String,
    #[serde(default)]
    pub servers_attention: bool,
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
    SessionFailed,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    pub server_version: String,
    pub server_now: f64,
    pub started_at: f64,
    pub attended: bool,
    pub notify: bool,
    #[serde(default)]
    pub total_projects: u32,
    #[serde(default)]
    pub rollup: WatchRollup,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<WatchServer>,
    #[serde(default)]
    pub needs: Vec<WatchFeedItem>,
    #[serde(default)]
    pub running: Vec<WatchFeedItem>,
    #[serde(default)]
    pub ready: Vec<WatchFeedItem>,
    #[serde(default)]
    pub projects: Vec<WatchProject>,
}

impl WatchSnapshot {
    pub fn same_state(&self, other: &Self) -> bool {
        self.format == other.format
            && self.server_id == other.server_id
            && self.server_version == other.server_version
            && self.started_at == other.started_at
            && self.attended == other.attended
            && self.notify == other.notify
            && self.total_projects == other.total_projects
            && self.rollup == other.rollup
            && self.servers == other.servers
            && self.needs == other.needs
            && self.running == other.running
            && self.ready == other.ready
            && self.projects == other.projects
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchFeedItem {
    pub id: String,
    pub title: String,
    pub project_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server_tag: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub sub_tail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<WatchNeedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u32>,
    #[serde(default)]
    pub since: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default)]
    pub workstream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<NoticeAbout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click_target: Option<WatchClickTarget>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchReady {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_title: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u32>,
    #[serde(default)]
    pub since: Option<f64>,
    #[serde(default)]
    pub workstream_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<NoticeAbout>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchProject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub show_server: bool,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server_tag: String,
    #[serde(default)]
    pub sub: String,
    #[serde(default)]
    pub running_label: String,
    #[serde(default)]
    pub has_need: bool,
    #[serde(default)]
    pub expandable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline_kind: Option<WatchNeedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline_since: Option<f64>,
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
    pub ready: Vec<WatchReady>,
    #[serde(default)]
    pub queue: WatchQueue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchNeed {
    pub id: String,
    pub kind: WatchNeedKind,
    #[serde(default)]
    pub label: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_title: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_stage")]
    pub stage: Option<Stage>,
    #[serde(default)]
    pub sub: String,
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
    pub active: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub front_label: String,
    #[serde(default)]
    pub front: Option<WatchQueueFront>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click_target: Option<WatchClickTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchQueueFront {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workstream_id: Option<String>,
    pub title: String,
    pub state: WatchQueueState,
}
