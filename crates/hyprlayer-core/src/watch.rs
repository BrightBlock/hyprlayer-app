use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use hyprlayer_models::workstream::{ObservedPr, PrState};
use hyprlayer_models::{
    GoalBrief, GoalPauseReason, GoalStatus, GoalStep, HostStats, LeadQueueState, MergeEntry,
    MergeEntryState, MergeLine, MergeLineState, NoticeAbout, PtyAgent, PtyAgentState, Session,
    SessionState, Stage, WATCH_FORMAT, WatchClickTarget, WatchFeedItem, WatchHeadline, WatchNeed,
    WatchNeedKind, WatchProject, WatchQueue, WatchQueueFront, WatchQueueState, WatchReady,
    WatchRollup, WatchRun, WatchServer, WatchServerState, WatchSnapshot, WatchStatsDisplay,
    WatchTargetKind,
};
use serde::Serialize;

pub const ACTIVE_WINDOW_MS: f64 = 48.0 * 60.0 * 60.0 * 1000.0;
pub const FAILED_WINDOW_MS: f64 = 30.0 * 60.0 * 1000.0;
const LEAD_TITLE: &str = "Lead Engineer";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Activity {
    Review,
    Background,
    Error,
    Working,
    NeedsYou,
}

impl Activity {
    pub fn running(self) -> bool {
        matches!(self, Self::Working | Self::Background)
    }

    pub fn priority(self) -> u8 {
        match self {
            Self::Review => 1,
            Self::Background => 2,
            Self::Working => 3,
            Self::Error => 4,
            Self::NeedsYou => 5,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Background => "background",
            Self::Error => "error",
            Self::Working => "working",
            Self::NeedsYou => "needs-you",
        }
    }
}

pub fn goal_activity(brief: Option<&GoalBrief>) -> Option<Activity> {
    let brief = brief?;
    match brief.status {
        GoalStatus::Running if brief.step == Some(GoalStep::Waiting) => Some(Activity::NeedsYou),
        GoalStatus::Running => Some(Activity::Working),
        GoalStatus::Paused => brief
            .pause_reason
            .filter(|r| *r != GoalPauseReason::User)
            .map(|_| Activity::NeedsYou),
        GoalStatus::Met => Some(Activity::Review),
        _ => None,
    }
}

pub fn registry_activity(session: &Session) -> Option<Activity> {
    goal_activity(session.goal.as_ref()).or(match session.state {
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion => {
            Some(Activity::NeedsYou)
        }
        SessionState::Starting => Some(Activity::Working),
        _ if session.working => Some(Activity::Working),
        _ => None,
    })
}

pub fn pty_activity(state: PtyAgentState) -> Option<Activity> {
    match state {
        PtyAgentState::Working => Some(Activity::Working),
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => {
            Some(Activity::NeedsYou)
        }
        PtyAgentState::Idle | PtyAgentState::Starting | PtyAgentState::Exited => None,
    }
}

pub fn stale_lead(sitting: Option<&str>, is_lead: bool, id: &str) -> bool {
    is_lead && sitting.is_some_and(|seat| seat != id)
}

pub fn server_activity<'a>(
    sessions: impl IntoIterator<Item = &'a Session>,
    pty: &[PtyAgent],
    workstream: &str,
    sitting_lead: Option<&str>,
) -> Option<Activity> {
    let registry = sessions
        .into_iter()
        .filter(|s| s.workstream_id == workstream && !stale_lead(sitting_lead, s.lead, &s.id))
        .filter_map(registry_activity)
        .max();
    let pty = pty
        .iter()
        .filter(|a| a.hooked && a.workstream_id == workstream)
        .filter_map(|a| pty_activity(a.state))
        .max();
    registry.max(pty)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeUserNeed {
    Ok,
    Stopped,
}

pub fn entry_needs_ok(entry: &MergeEntry) -> bool {
    matches!(entry.state, MergeEntryState::NeedsOk { .. })
}

pub fn merge_entry_needs_user(
    line: &MergeLine,
    entry: &MergeEntry,
    in_line: bool,
    entry_idx: usize,
) -> Option<MergeUserNeed> {
    if !in_line {
        return None;
    }
    if entry_needs_ok(entry) {
        return Some(MergeUserNeed::Ok);
    }
    if entry_idx == 0 && matches!(line.state, MergeLineState::Stopped { .. }) {
        return Some(MergeUserNeed::Stopped);
    }
    None
}

#[derive(Debug, Clone)]
pub struct WatchQueueItem {
    pub id: String,
    pub workstream_id: Option<String>,
    pub title: String,
    pub state: LeadQueueState,
}

#[derive(Debug, Clone)]
pub struct WatchProjectInput {
    pub path: String,
    pub name: String,
    pub last_active_at: Option<f64>,
    pub sitting_lead: Option<String>,
    pub queue: Vec<WatchQueueItem>,
    pub merge_lines: Vec<MergeLine>,
}

#[derive(Debug, Clone)]
pub struct WatchWorkstreamMeta {
    pub project_path: String,
    pub title: String,
    pub lead: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchAskKind {
    Permission,
    Question,
}

#[derive(Debug, Clone)]
pub struct WatchOpenAsk {
    pub seq: i64,
    pub kind: WatchAskKind,
    pub request_id: String,
    pub created_at: f64,
}

#[derive(Debug, Clone)]
pub struct WatchSessionInput {
    pub session: Session,
    pub workstream_title: String,
    pub workstream_lead: bool,
    pub project_path: String,
    pub turn_started_at: Option<f64>,
    pub open_ask: Option<WatchOpenAsk>,
}

#[derive(Debug, Clone)]
pub struct WatchPtyInput {
    pub agent: PtyAgent,
    pub ask_seq: u64,
    pub last_turn_at: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct WatchRecentWorkstream {
    pub workstream_id: String,
    pub project_path: String,
    pub title: String,
    pub pr_number: Option<u32>,
    pub observed_pr: Option<ObservedPr>,
    pub updated_at: f64,
    pub latest_session_id: Option<String>,
    pub latest_session_title: Option<String>,
    pub latest_session_state: Option<SessionState>,
    pub latest_session_ended_at: Option<f64>,
    pub latest_session_event_at: Option<f64>,
    pub person_stopped: bool,
    pub has_turn_done: bool,
    pub last_turn_stopped: bool,
    pub last_turn_failed: bool,
}

#[derive(Debug, Clone)]
pub struct WatchInput {
    pub server_id: Option<String>,
    pub server_version: String,
    pub server_now: f64,
    pub started_at: f64,
    pub attended: bool,
    pub notify: bool,
    pub projects: Vec<WatchProjectInput>,
    pub workstreams: HashMap<String, WatchWorkstreamMeta>,
    pub sessions: Vec<WatchSessionInput>,
    pub pty_agents: Vec<WatchPtyInput>,
    pub recent_workstreams: Vec<WatchRecentWorkstream>,
}

#[derive(Debug, Clone)]
pub struct WatchSourceInput {
    pub id: String,
    pub name: String,
    pub local: bool,
    pub state: WatchServerState,
    pub snapshot: Option<WatchSnapshot>,
    pub received_at_ms: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct WatchBuild {
    pub snapshot: WatchSnapshot,
    pub next_expiry_ms: Option<f64>,
}

pub fn need_kind_label(kind: WatchNeedKind) -> &'static str {
    match kind {
        WatchNeedKind::Question => "Question",
        WatchNeedKind::Permission => "Needs approval",
        WatchNeedKind::GoalWaiting => "Goal needs input",
        WatchNeedKind::GoalPaused => "Goal paused",
        WatchNeedKind::MergeOk => "Merge needs your OK",
        WatchNeedKind::MergeStopped => "Merge queue stopped",
        WatchNeedKind::MergeFailed => "Checks failed",
        WatchNeedKind::MergeConflict => "Merge conflict",
        WatchNeedKind::SessionFailed => "Failed",
        WatchNeedKind::Unknown => "Needs attention",
    }
}

pub fn stage_present_label(stage: Option<Stage>, lead: bool) -> &'static str {
    if lead {
        return "Working";
    }
    match stage {
        Some(Stage::Research) => "Research",
        Some(Stage::Plan) => "Planning",
        Some(Stage::Implement) => "Implementing",
        Some(Stage::Validate) => "Validating",
        Some(Stage::Commit) => "Committing",
        Some(Stage::Ship) => "Shipping",
        Some(Stage::Revise) => "Revising",
        Some(Stage::General) | None => "Working",
    }
}

fn row_title(is_lead: bool, workstream_title: &str, chat_title: Option<&str>) -> String {
    if is_lead {
        return LEAD_TITLE.to_string();
    }
    non_empty(Some(workstream_title))
        .or_else(|| non_empty(chat_title))
        .unwrap_or("")
        .to_string()
}

fn disambiguation_chat_title<'a>(row_title: &str, chat_title: Option<&'a str>) -> Option<&'a str> {
    let chat = non_empty(chat_title)?;
    (!chat.eq_ignore_ascii_case(row_title.trim())).then_some(chat)
}

fn format_sub_tail(server_tag: &str, detail: &str) -> String {
    match (server_tag.trim(), detail.trim()) {
        ("", "") => String::new(),
        ("", d) => format!("· {d}"),
        (s, "") => s.to_string(),
        (s, d) => format!("{s} · {d}"),
    }
}

fn format_sub_tail_with_chat(server_tag: &str, detail: &str, chat_title: Option<&str>) -> String {
    let detail_with_chat = match (detail.trim(), non_empty(chat_title)) {
        ("", Some(chat)) => chat.to_string(),
        (d, Some(chat)) => format!("{d} · {chat}"),
        (d, None) => d.to_string(),
    };
    format_sub_tail(server_tag, &detail_with_chat)
}

pub fn run_sub_label(stage: Option<Stage>, lead: bool) -> String {
    if lead {
        return String::new();
    }
    let Some(stage) = stage else {
        return String::new();
    };
    let s = stage.as_str().trim();
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

pub fn server_state_label(state: WatchServerState) -> &'static str {
    match state {
        WatchServerState::Offline => "Offline",
        WatchServerState::SignIn => "Sign in",
        WatchServerState::UpdateNeeded => "Update needed",
        WatchServerState::NotRunning => "Not running",
        WatchServerState::Refused => "Access refused",
        WatchServerState::Connecting => "Connecting",
        WatchServerState::Connected | WatchServerState::Unknown => "",
    }
}

pub fn server_state_actionable(state: WatchServerState) -> bool {
    matches!(
        state,
        WatchServerState::SignIn
            | WatchServerState::UpdateNeeded
            | WatchServerState::NotRunning
            | WatchServerState::Refused
    )
}

pub fn format_queue_summary(planned: u32, merging: u32, stopped: bool) -> String {
    let mut parts = Vec::new();
    if planned > 0 {
        parts.push(format!("{planned} planned"));
    }
    if merging > 0 {
        parts.push(format!("{merging} to merge"));
    }
    if parts.is_empty() && stopped {
        return "Stopped".to_string();
    }
    parts.join(" · ")
}

pub fn format_queue_front(front: Option<&WatchQueueFront>) -> String {
    let Some(front) = front else {
        return String::new();
    };
    if front.title.is_empty() {
        return String::new();
    }
    match front.state {
        WatchQueueState::Stopped => format!("Stopped: {}", front.title),
        WatchQueueState::Running => format!("Running: {}", front.title),
        WatchQueueState::Queued => format!("Next: {}", front.title),
        WatchQueueState::Unknown => front.title.clone(),
    }
}

fn format_gib(bytes: f64) -> String {
    let gb = bytes / 1_073_741_824.0;
    if gb < 10.0 {
        format!("{gb:.1}")
    } else {
        format!("{gb:.0}")
    }
}

pub fn format_stats_display(stats: &HostStats) -> WatchStatsDisplay {
    let mut header_parts = Vec::new();
    let mut row_parts = Vec::new();

    let (cpu_ratio, cpu_label) = match stats.cpu_percent {
        Some(pct) if pct.is_finite() => {
            let rounded = pct.round() as i64;
            let text = format!("{rounded}%");
            header_parts.push(format!("CPU {text}"));
            row_parts.push(format!("CPU {text}"));
            (Some((pct / 100.0).clamp(0.0, 1.0)), text)
        }
        _ => (None, String::new()),
    };

    let (memory_ratio, memory_label) = if stats.memory_total > 0.0 && stats.memory_total.is_finite()
    {
        let ratio = (stats.memory_used / stats.memory_total).clamp(0.0, 1.0) as f32;
        let pct = (100.0 * stats.memory_used / stats.memory_total).round() as i64;
        header_parts.push(format!("Memory {pct}%"));
        row_parts.push(format!("Memory {pct}%"));
        (
            Some(ratio),
            format!(
                "{} / {} GB",
                format_gib(stats.memory_used),
                format_gib(stats.memory_total)
            ),
        )
    } else {
        (None, String::new())
    };

    let load_label = match stats.load {
        Some([one, ..]) if one.is_finite() => {
            row_parts.push(format!("Load {one:.1}"));
            format!("{one:.1} on {} cores", stats.cpus)
        }
        _ => String::new(),
    };

    WatchStatsDisplay {
        header_summary: header_parts.join(" · "),
        row_summary: row_parts.join(" · "),
        cpu_ratio,
        cpu_label,
        memory_ratio,
        memory_label,
        load_label,
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn max_time(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn cmp_opt_f64(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn cmp_opt_f64_desc(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn session_need_or_run(
    item: &WatchSessionInput,
    sitting_lead: Option<&str>,
) -> (Option<WatchNeed>, Option<WatchRun>) {
    let session = &item.session;
    if stale_lead(sitting_lead, session.lead, &session.id) {
        return (None, None);
    }
    let is_lead = session.lead || item.workstream_lead;
    let title = row_title(is_lead, &item.workstream_title, session.title.as_deref());
    let chat_title = non_empty(session.title.as_deref()).map(str::to_string);
    let target = NoticeAbout::Session {
        session_id: session.id.clone(),
    };
    match registry_activity(session) {
        Some(Activity::NeedsYou) => {
            let (kind, id, since) = match session
                .goal
                .as_ref()
                .filter(|g| goal_activity(Some(g)) == Some(Activity::NeedsYou))
            {
                Some(goal) if goal.status == GoalStatus::Running => {
                    let key = item
                        .open_ask
                        .as_ref()
                        .map(|a| format!("{}:{}", a.seq, a.request_id))
                        .unwrap_or_else(|| goal.iteration.to_string());
                    let since = item
                        .open_ask
                        .as_ref()
                        .map(|a| a.created_at)
                        .or(session.last_active_at);
                    (
                        WatchNeedKind::GoalWaiting,
                        format!("goal_waiting:{}:{}:{key}", session.id, goal.id),
                        since,
                    )
                }
                Some(goal) => {
                    let reason = goal
                        .pause_reason
                        .map(GoalPauseReason::as_str)
                        .unwrap_or("paused");
                    (
                        WatchNeedKind::GoalPaused,
                        format!(
                            "goal_paused:{}:{}:{}:{reason}",
                            session.id, goal.id, goal.iteration
                        ),
                        session.last_active_at,
                    )
                }
                None => {
                    let (kind, tag) = match item.open_ask.as_ref().map(|a| a.kind) {
                        Some(WatchAskKind::Permission) => (WatchNeedKind::Permission, "permission"),
                        Some(WatchAskKind::Question) => (WatchNeedKind::Question, "question"),
                        None => match session.state {
                            SessionState::AwaitingQuestion => (WatchNeedKind::Question, "question"),
                            _ => (WatchNeedKind::Permission, "permission"),
                        },
                    };
                    let since = item
                        .open_ask
                        .as_ref()
                        .map(|a| a.created_at)
                        .or(session.last_active_at);
                    let key = item
                        .open_ask
                        .as_ref()
                        .map(|a| format!("{}:{}", a.seq, a.request_id))
                        .unwrap_or_else(|| {
                            since.map(|t| (t as i64).to_string()).unwrap_or_default()
                        });
                    (kind, format!("{tag}:session:{}:{key}", session.id), since)
                }
            };
            (
                Some(WatchNeed {
                    id,
                    kind,
                    label: need_kind_label(kind).to_string(),
                    title,
                    chat_title,
                    since,
                    workstream_id: Some(session.workstream_id.clone()),
                    target,
                }),
                None,
            )
        }
        Some(Activity::Working) => (
            None,
            Some(WatchRun {
                id: format!("session:{}", session.id),
                title,
                chat_title,
                stage: Some(session.stage),
                sub: run_sub_label(Some(session.stage), is_lead),
                lead: is_lead,
                since: item.turn_started_at.or(Some(session.started_at)),
                workstream_id: Some(session.workstream_id.clone()),
                target,
            }),
        ),
        _ => (None, None),
    }
}

fn pty_need_or_run(
    item: &WatchPtyInput,
    ws: &WatchWorkstreamMeta,
) -> (Option<WatchNeed>, Option<WatchRun>) {
    let agent = &item.agent;
    if !agent.hooked {
        return (None, None);
    }
    let title = row_title(ws.lead, &ws.title, agent.title.as_deref());
    let chat_title = non_empty(agent.title.as_deref()).map(str::to_string);
    let target = NoticeAbout::Terminal {
        terminal_id: agent.terminal_id.clone(),
    };
    match pty_activity(agent.state) {
        Some(Activity::NeedsYou) => {
            let (kind, tag) = match agent.state {
                PtyAgentState::AwaitingQuestion => (WatchNeedKind::Question, "question"),
                _ => (WatchNeedKind::Permission, "permission"),
            };
            (
                Some(WatchNeed {
                    id: format!("{tag}:terminal:{}:{}", agent.terminal_id, item.ask_seq),
                    kind,
                    label: need_kind_label(kind).to_string(),
                    title,
                    chat_title,
                    since: None,
                    workstream_id: Some(agent.workstream_id.clone()),
                    target,
                }),
                None,
            )
        }
        Some(Activity::Working) => (
            None,
            Some(WatchRun {
                id: format!("terminal:{}", agent.terminal_id),
                title,
                chat_title,
                stage: agent.stage,
                sub: run_sub_label(agent.stage, ws.lead),
                lead: ws.lead,
                since: agent.turn_started_at,
                workstream_id: Some(agent.workstream_id.clone()),
                target,
            }),
        ),
        _ => (None, None),
    }
}

fn merge_line_summary(lines: &[MergeLine]) -> (Vec<WatchNeed>, u32, bool, Option<String>) {
    let mut needs = Vec::new();
    let mut merging = 0u32;
    let mut active = false;
    let mut stopped_label: Option<String> = None;

    for line in lines {
        if matches!(line.state, MergeLineState::CheckingTarget { .. }) {
            active = true;
        }
        if let MergeLineState::Stopped { stop, .. } = &line.state
            && stopped_label.is_none()
        {
            stopped_label = Some(stop.label(&line.target));
        }
        let target = NoticeAbout::MergeQueue {
            project_path: line.project_path.clone(),
        };
        for (idx, entry) in line.in_line.iter().enumerate() {
            if matches!(
                entry.state,
                MergeEntryState::Waiting { .. }
                    | MergeEntryState::Checking { .. }
                    | MergeEntryState::NeedsOk { .. }
                    | MergeEntryState::Merging { .. }
                    | MergeEntryState::WaitsForBase { .. }
            ) {
                merging += 1;
            }
            if matches!(
                entry.state,
                MergeEntryState::Checking { .. } | MergeEntryState::Merging { .. }
            ) {
                active = true;
            }
            match merge_entry_needs_user(line, entry, true, idx) {
                Some(MergeUserNeed::Ok) => {
                    let since = match entry.state {
                        MergeEntryState::NeedsOk { since } => Some(since),
                        _ => None,
                    };
                    let stamp = since.map(|t| t as i64).unwrap_or(0);
                    needs.push(WatchNeed {
                        id: format!(
                            "merge_ok:{}:{}:{stamp}",
                            line.project_path, entry.workstream_id
                        ),
                        kind: WatchNeedKind::MergeOk,
                        label: need_kind_label(WatchNeedKind::MergeOk).to_string(),
                        title: entry.title.clone(),
                        chat_title: None,
                        since,
                        workstream_id: Some(entry.workstream_id.clone()),
                        target: target.clone(),
                    });
                }
                Some(MergeUserNeed::Stopped) => {
                    let since = match line.state {
                        MergeLineState::Stopped { since, .. } => Some(since),
                        _ => None,
                    };
                    let stamp = since.map(|t| t as i64).unwrap_or(0);
                    needs.push(WatchNeed {
                        id: format!(
                            "merge_stopped:{}:{}:{stamp}",
                            line.project_path, line.target
                        ),
                        kind: WatchNeedKind::MergeStopped,
                        label: need_kind_label(WatchNeedKind::MergeStopped).to_string(),
                        title: entry.title.clone(),
                        chat_title: None,
                        since,
                        workstream_id: Some(entry.workstream_id.clone()),
                        target: target.clone(),
                    });
                }
                None => {}
            }
        }
        for entry in line.in_line.iter().chain(line.out.iter()) {
            if entry.agent_fixing_since.is_some() {
                continue;
            }
            match entry.state {
                MergeEntryState::Failed { since, .. } => needs.push(WatchNeed {
                    id: format!(
                        "merge_failed:{}:{}:{}",
                        line.project_path, entry.workstream_id, since as i64
                    ),
                    kind: WatchNeedKind::MergeFailed,
                    label: need_kind_label(WatchNeedKind::MergeFailed).to_string(),
                    title: entry.title.clone(),
                    chat_title: None,
                    since: Some(since),
                    workstream_id: Some(entry.workstream_id.clone()),
                    target: target.clone(),
                }),
                MergeEntryState::Conflict { since, .. } => needs.push(WatchNeed {
                    id: format!(
                        "merge_conflict:{}:{}:{}",
                        line.project_path, entry.workstream_id, since as i64
                    ),
                    kind: WatchNeedKind::MergeConflict,
                    label: need_kind_label(WatchNeedKind::MergeConflict).to_string(),
                    title: entry.title.clone(),
                    chat_title: None,
                    since: Some(since),
                    workstream_id: Some(entry.workstream_id.clone()),
                    target: target.clone(),
                }),
                _ => {}
            }
        }
    }

    (needs, merging, active, stopped_label)
}

fn build_queue(
    items: &[WatchQueueItem],
    merging: u32,
    stopped_label: Option<String>,
) -> WatchQueue {
    let planned = items
        .iter()
        .filter(|i| i.state == LeadQueueState::Queued)
        .count() as u32;
    let stopped = stopped_label.is_some();
    let front = match stopped_label {
        Some(title) => Some(WatchQueueFront {
            id: None,
            workstream_id: None,
            title,
            state: WatchQueueState::Stopped,
        }),
        None => items
            .iter()
            .find(|i| i.state == LeadQueueState::Running)
            .or_else(|| items.iter().find(|i| i.state == LeadQueueState::Queued))
            .map(|i| WatchQueueFront {
                id: Some(i.id.clone()),
                workstream_id: i.workstream_id.clone(),
                title: i.title.clone(),
                state: match i.state {
                    LeadQueueState::Running => WatchQueueState::Running,
                    LeadQueueState::Queued => WatchQueueState::Queued,
                    LeadQueueState::Done => WatchQueueState::Unknown,
                },
            }),
    };
    let active = planned > 0 || merging > 0 || stopped;
    let summary = format_queue_summary(planned, merging, stopped);
    let front_label = format_queue_front(front.as_ref());
    WatchQueue {
        planned,
        merging,
        stopped,
        active,
        summary,
        front_label,
        front,
        click_target: None,
    }
}

fn fill_project_display(project: &mut WatchProject) {
    let server_id = project.server_id.as_deref().unwrap_or("local");
    project.key = format!("{server_id}:{}", project.path);
    project.server_tag = match project.server_name.as_deref() {
        Some(srv) if project.show_server && !srv.is_empty() => {
            if server_id == "local" && srv == "This machine" {
                "on this machine".to_string()
            } else {
                format!("on {srv}")
            }
        }
        _ => String::new(),
    };
    project.display_name = if project.server_tag.is_empty() {
        project.name.clone()
    } else {
        format!("{} {}", project.name, project.server_tag)
    };
    project.has_need = match &project.headline {
        Some(WatchHeadline::Need { .. }) => true,
        Some(WatchHeadline::Running { .. }) => false,
        _ => !project.needs.is_empty(),
    };
    project.expandable = project.needs.len() + project.running.len() > 1;
    project.running_label = if project.running.is_empty() {
        String::new()
    } else {
        format!("{} running", project.running.len())
    };
    project.headline_kind = match &project.headline {
        Some(WatchHeadline::Need { need_kind, .. }) => Some(*need_kind),
        _ => project.needs.first().map(|n| n.kind),
    };
    project.headline_since = match &project.headline {
        Some(WatchHeadline::Need { since, .. }) => *since,
        _ if !project.needs.is_empty() => project.needs[0].since,
        _ => None,
    };
    project.sub = match &project.headline {
        Some(WatchHeadline::Need {
            need_kind, title, ..
        }) => format!("{} · {title}", need_kind_label(*need_kind)),
        Some(WatchHeadline::Running { title, .. }) => title.clone(),
        _ if !project.needs.is_empty() => format!(
            "{} · {}",
            need_kind_label(project.needs[0].kind),
            project.needs[0].title
        ),
        _ if !project.running.is_empty() => project.running[0].title.clone(),
        _ => String::new(),
    };
    for need in &mut project.needs {
        if need.label.is_empty() {
            need.label = need_kind_label(need.kind).to_string();
        }
    }
    for run in &mut project.running {
        if run.sub.is_empty() && !run.lead {
            run.sub = run_sub_label(run.stage, run.lead);
        }
    }
    project.queue.active =
        project.queue.planned > 0 || project.queue.merging > 0 || project.queue.stopped;
    project.queue.summary = format_queue_summary(
        project.queue.planned,
        project.queue.merging,
        project.queue.stopped,
    );
    project.queue.front_label = format_queue_front(project.queue.front.as_ref());
    project.queue.click_target = if project.queue.active {
        let target = if project.queue.stopped {
            WatchTargetKind::MergeQueue {
                project_path: project.path.clone(),
            }
        } else {
            WatchTargetKind::Queue {
                project_path: project.path.clone(),
                queue_item_id: project.queue.front.as_ref().and_then(|f| f.id.clone()),
                workstream_id: project
                    .queue
                    .front
                    .as_ref()
                    .and_then(|f| f.workstream_id.clone()),
            }
        };
        Some(WatchClickTarget {
            server_id: server_id.to_string(),
            project_path: Some(project.path.clone()),
            workstream_id: project
                .queue
                .front
                .as_ref()
                .and_then(|f| f.workstream_id.clone()),
            target,
        })
    } else {
        None
    };
}

fn project_bucket(project: &WatchProject) -> u8 {
    if !project.needs.is_empty() {
        0
    } else if !project.running.is_empty() {
        1
    } else {
        2
    }
}

fn project_headline(needs: &[WatchNeed], running: &[WatchRun]) -> Option<WatchHeadline> {
    if let Some(need) = needs.first() {
        Some(WatchHeadline::Need {
            need_kind: need.kind,
            title: need.title.clone(),
            since: need.since,
        })
    } else {
        running.first().map(|run| WatchHeadline::Running {
            title: run.title.clone(),
            stage: run.stage,
            lead: run.lead,
            since: run.since,
        })
    }
}

pub fn build_snapshot(input: WatchInput) -> WatchBuild {
    let mut sessions_by_project: HashMap<&str, Vec<&WatchSessionInput>> = HashMap::new();
    for session in &input.sessions {
        sessions_by_project
            .entry(session.project_path.as_str())
            .or_default()
            .push(session);
    }

    let mut ptys_by_project: HashMap<&str, Vec<(&WatchPtyInput, &WatchWorkstreamMeta)>> =
        HashMap::new();
    let mut pty_last_active: HashMap<&str, f64> = HashMap::new();
    for pty in &input.pty_agents {
        if !pty.agent.hooked {
            continue;
        }
        let Some(ws) = input.workstreams.get(&pty.agent.workstream_id) else {
            continue;
        };
        if let Some(at) = max_time(pty.last_turn_at, pty.agent.turn_started_at) {
            pty_last_active
                .entry(ws.project_path.as_str())
                .and_modify(|cur| *cur = cur.max(at))
                .or_insert(at);
        }
        ptys_by_project
            .entry(ws.project_path.as_str())
            .or_default()
            .push((pty, ws));
    }

    let mut recent_by_project: HashMap<&str, Vec<&WatchRecentWorkstream>> = HashMap::new();
    for ws in &input.recent_workstreams {
        recent_by_project
            .entry(ws.project_path.as_str())
            .or_default()
            .push(ws);
    }

    let total_projects = input.projects.len() as u32;
    let mut projects: Vec<(usize, WatchProject)> = Vec::new();
    let mut next_expiry_ms: Option<f64> = None;

    for (index, project) in input.projects.iter().enumerate() {
        let path = project.path.as_str();
        let (mut needs, merging, has_active_merge, stopped_label) =
            merge_line_summary(&project.merge_lines);
        let mut running = Vec::new();
        let mut ready = Vec::new();

        if let Some(items) = sessions_by_project.get(path) {
            for item in items {
                let (need, run) = session_need_or_run(item, project.sitting_lead.as_deref());
                if let Some(need) = need {
                    needs.push(need);
                }
                if let Some(run) = run {
                    running.push(run);
                }
            }
        }
        if let Some(items) = ptys_by_project.get(path) {
            for (pty, ws) in items {
                let (need, run) = pty_need_or_run(pty, ws);
                if let Some(need) = need {
                    needs.push(need);
                }
                if let Some(run) = run {
                    running.push(run);
                }
            }
        }

        let mut busy_workstreams: HashSet<String> = HashSet::new();
        for need in &needs {
            if let Some(ws_id) = need.workstream_id.as_deref() {
                busy_workstreams.insert(ws_id.to_string());
            }
        }
        for run in &running {
            if let Some(ws_id) = run.workstream_id.as_deref() {
                busy_workstreams.insert(ws_id.to_string());
            }
        }

        if let Some(items) = recent_by_project.get(path) {
            for ws in items {
                if busy_workstreams.contains(ws.workstream_id.as_str()) {
                    continue;
                }
                let sess_at = max_time(ws.latest_session_event_at, ws.latest_session_ended_at);
                let title = row_title(false, &ws.title, ws.latest_session_title.as_deref());
                let chat_title = non_empty(ws.latest_session_title.as_deref()).map(str::to_string);
                let pr_closed_or_merged = ws
                    .observed_pr
                    .is_some_and(|p| matches!(p.state, PrState::Merged | PrState::Closed));
                if pr_closed_or_merged {
                    continue;
                }
                let open_pr = ws
                    .observed_pr
                    .filter(|p| p.state == PrState::Open)
                    .map(|p| p.number)
                    .or_else(|| {
                        if ws.observed_pr.is_none() {
                            ws.pr_number
                        } else {
                            None
                        }
                    });
                if let Some(sid) = ws.latest_session_id.as_deref()
                    && !ws.person_stopped
                    && !ws.last_turn_stopped
                    && matches!(
                        ws.latest_session_state,
                        Some(SessionState::Crashed | SessionState::SpawnFailed)
                    )
                    && let Some(at) = sess_at
                    && input.server_now - at < FAILED_WINDOW_MS
                {
                    let expires_at = at + FAILED_WINDOW_MS;
                    next_expiry_ms =
                        Some(next_expiry_ms.map_or(expires_at, |cur| cur.min(expires_at)));
                    needs.push(WatchNeed {
                        id: format!("failed:session:{sid}:{}", at as i64),
                        kind: WatchNeedKind::SessionFailed,
                        label: need_kind_label(WatchNeedKind::SessionFailed).to_string(),
                        title,
                        chat_title,
                        since: Some(at),
                        workstream_id: Some(ws.workstream_id.clone()),
                        target: NoticeAbout::Session {
                            session_id: sid.to_string(),
                        },
                    });
                } else if let Some(pr) = open_pr {
                    ready.push(WatchReady {
                        id: format!("ready:pr:{}:{pr}", ws.workstream_id),
                        title,
                        chat_title,
                        label: format!("PR #{pr} open"),
                        pr_number: Some(pr),
                        since: max_time(sess_at, Some(ws.updated_at)),
                        workstream_id: Some(ws.workstream_id.clone()),
                        target: ws.latest_session_id.as_ref().map(|session_id| {
                            NoticeAbout::Session {
                                session_id: session_id.clone(),
                            }
                        }),
                    });
                } else if let Some(sid) = ws.latest_session_id.as_deref()
                    && !ws.person_stopped
                    && !ws.last_turn_stopped
                    && !ws.last_turn_failed
                    && matches!(
                        ws.latest_session_state,
                        Some(SessionState::Completed | SessionState::Idle | SessionState::Running)
                    )
                    && (ws.has_turn_done
                        || ws.latest_session_state == Some(SessionState::Completed))
                    && let Some(at) = sess_at
                    && input.server_now - at < ACTIVE_WINDOW_MS
                {
                    let expires_at = at + ACTIVE_WINDOW_MS;
                    next_expiry_ms =
                        Some(next_expiry_ms.map_or(expires_at, |cur| cur.min(expires_at)));
                    ready.push(WatchReady {
                        id: format!("ready:session:{sid}"),
                        title,
                        chat_title,
                        label: "Finished".to_string(),
                        pr_number: None,
                        since: Some(at),
                        workstream_id: Some(ws.workstream_id.clone()),
                        target: Some(NoticeAbout::Session {
                            session_id: sid.to_string(),
                        }),
                    });
                }
            }
        }

        let last_active_at = max_time(project.last_active_at, pty_last_active.get(path).copied());
        let pinned = !needs.is_empty()
            || !running.is_empty()
            || !ready.is_empty()
            || has_active_merge
            || stopped_label.is_some();
        let recent = last_active_at.is_some_and(|at| input.server_now - at < ACTIVE_WINDOW_MS);
        if !pinned && !recent {
            continue;
        }
        if !pinned && let Some(at) = last_active_at {
            let expires_at = at + ACTIVE_WINDOW_MS;
            next_expiry_ms = Some(next_expiry_ms.map_or(expires_at, |cur| cur.min(expires_at)));
        }

        needs.sort_by(|a, b| {
            cmp_opt_f64(a.since, b.since)
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| a.id.cmp(&b.id))
        });
        running.sort_by(|a, b| {
            b.lead
                .cmp(&a.lead)
                .then_with(|| cmp_opt_f64(a.since, b.since))
                .then_with(|| a.id.cmp(&b.id))
        });
        ready.sort_by(|a, b| cmp_opt_f64_desc(a.since, b.since).then_with(|| a.id.cmp(&b.id)));

        let headline = project_headline(&needs, &running);
        let mut proj = WatchProject {
            server_id: None,
            server_name: None,
            show_server: false,
            key: String::new(),
            display_name: String::new(),
            server_tag: String::new(),
            sub: String::new(),
            running_label: String::new(),
            has_need: false,
            expandable: false,
            headline_kind: None,
            headline_since: None,
            path: project.path.clone(),
            name: project.name.clone(),
            last_active_at,
            headline,
            needs,
            running,
            ready,
            queue: build_queue(&project.queue, merging, stopped_label),
        };
        fill_project_display(&mut proj);
        projects.push((index, proj));
    }

    projects.sort_by(|(ia, a), (ib, b)| {
        let ba = project_bucket(a);
        let bb = project_bucket(b);
        ba.cmp(&bb)
            .then_with(|| match ba {
                0 => cmp_opt_f64(
                    a.needs.first().and_then(|n| n.since),
                    b.needs.first().and_then(|n| n.since),
                ),
                2 => cmp_opt_f64_desc(a.last_active_at, b.last_active_at),
                _ => Ordering::Equal,
            })
            .then_with(|| ia.cmp(ib))
    });

    let projects: Vec<WatchProject> = projects.into_iter().map(|(_, p)| p).collect();
    let (needs, running, ready) = build_feed_sections(&projects);
    let rollup = compute_rollup(&projects, &[], total_projects);

    WatchBuild {
        snapshot: WatchSnapshot {
            format: WATCH_FORMAT,
            server_id: input.server_id,
            server_version: input.server_version,
            server_now: input.server_now,
            started_at: input.started_at,
            attended: input.attended,
            notify: input.notify,
            total_projects,
            rollup,
            servers: Vec::new(),
            needs,
            running,
            ready,
            projects,
        },
        next_expiry_ms,
    }
}

fn click_target_from_notice(
    server_id: &str,
    project_path: &str,
    workstream_id: Option<&str>,
    notice: Option<&NoticeAbout>,
) -> Option<WatchClickTarget> {
    let target = match notice {
        Some(NoticeAbout::Session { session_id }) => WatchTargetKind::Session {
            session_id: session_id.clone(),
        },
        Some(NoticeAbout::Terminal { terminal_id }) => WatchTargetKind::Terminal {
            terminal_id: terminal_id.clone(),
        },
        Some(NoticeAbout::MergeQueue { project_path }) => WatchTargetKind::MergeQueue {
            project_path: project_path.clone(),
        },
        _ => WatchTargetKind::Workstream {
            workstream_id: workstream_id?.to_string(),
        },
    };
    Some(WatchClickTarget {
        server_id: server_id.to_string(),
        project_path: Some(project_path.to_string()),
        workstream_id: workstream_id.map(str::to_string),
        target,
    })
}

fn build_feed_sections(
    projects: &[WatchProject],
) -> (Vec<WatchFeedItem>, Vec<WatchFeedItem>, Vec<WatchFeedItem>) {
    let mut needs_ws_counts: HashMap<(&str, &str), usize> = HashMap::new();
    let mut running_ws_counts: HashMap<(&str, &str), usize> = HashMap::new();
    let mut ready_ws_counts: HashMap<(&str, &str), usize> = HashMap::new();
    for proj in projects {
        let server_id = proj.server_id.as_deref().unwrap_or("local");
        for need in &proj.needs {
            if let Some(ws_id) = need.workstream_id.as_deref() {
                *needs_ws_counts.entry((server_id, ws_id)).or_insert(0) += 1;
            }
        }
        for run in &proj.running {
            if let Some(ws_id) = run.workstream_id.as_deref() {
                *running_ws_counts.entry((server_id, ws_id)).or_insert(0) += 1;
            }
        }
        for item in &proj.ready {
            if let Some(ws_id) = item.workstream_id.as_deref() {
                *ready_ws_counts.entry((server_id, ws_id)).or_insert(0) += 1;
            }
        }
    }

    let mut needs = Vec::new();
    let mut running = Vec::new();
    let mut ready = Vec::new();

    for proj in projects {
        let server_id = proj.server_id.as_deref().unwrap_or("local");
        for need in &proj.needs {
            let detail = if need.label.is_empty() {
                need_kind_label(need.kind).to_string()
            } else {
                need.label.clone()
            };
            let duplicate = need
                .workstream_id
                .as_deref()
                .and_then(|ws_id| needs_ws_counts.get(&(server_id, ws_id)).copied())
                .unwrap_or(0)
                > 1;
            let chat = duplicate
                .then(|| disambiguation_chat_title(&need.title, need.chat_title.as_deref()))
                .flatten();
            let sub_tail = format_sub_tail_with_chat(&proj.server_tag, &detail, chat);
            let click_target = click_target_from_notice(
                server_id,
                &proj.path,
                need.workstream_id.as_deref(),
                Some(&need.target),
            );
            needs.push(WatchFeedItem {
                id: need.id.clone(),
                title: need.title.clone(),
                project_name: proj.name.clone(),
                project_path: proj.path.clone(),
                server_tag: proj.server_tag.clone(),
                detail,
                sub_tail,
                kind: Some(need.kind),
                pr_number: None,
                since: need.since,
                server_id: Some(server_id.to_string()),
                workstream_id: need.workstream_id.clone(),
                target: Some(need.target.clone()),
                click_target,
            });
        }
        for run in &proj.running {
            let detail = stage_present_label(run.stage, run.lead).to_string();
            let duplicate = run
                .workstream_id
                .as_deref()
                .and_then(|ws_id| running_ws_counts.get(&(server_id, ws_id)).copied())
                .unwrap_or(0)
                > 1;
            let chat = duplicate
                .then(|| disambiguation_chat_title(&run.title, run.chat_title.as_deref()))
                .flatten();
            let sub_tail = format_sub_tail_with_chat(&proj.server_tag, &detail, chat);
            let click_target = click_target_from_notice(
                server_id,
                &proj.path,
                run.workstream_id.as_deref(),
                Some(&run.target),
            );
            running.push(WatchFeedItem {
                id: run.id.clone(),
                title: run.title.clone(),
                project_name: proj.name.clone(),
                project_path: proj.path.clone(),
                server_tag: proj.server_tag.clone(),
                detail,
                sub_tail,
                kind: None,
                pr_number: None,
                since: run.since,
                server_id: Some(server_id.to_string()),
                workstream_id: run.workstream_id.clone(),
                target: Some(run.target.clone()),
                click_target,
            });
        }
        for item in &proj.ready {
            let detail = if item.label.is_empty() {
                "Finished".to_string()
            } else {
                item.label.clone()
            };
            let duplicate = item
                .workstream_id
                .as_deref()
                .and_then(|ws_id| ready_ws_counts.get(&(server_id, ws_id)).copied())
                .unwrap_or(0)
                > 1;
            let chat = duplicate
                .then(|| disambiguation_chat_title(&item.title, item.chat_title.as_deref()))
                .flatten();
            let sub_tail = format_sub_tail_with_chat(&proj.server_tag, &detail, chat);
            let click_target = click_target_from_notice(
                server_id,
                &proj.path,
                item.workstream_id.as_deref(),
                item.target.as_ref(),
            );
            ready.push(WatchFeedItem {
                id: item.id.clone(),
                title: item.title.clone(),
                project_name: proj.name.clone(),
                project_path: proj.path.clone(),
                server_tag: proj.server_tag.clone(),
                detail,
                sub_tail,
                kind: None,
                pr_number: item.pr_number,
                since: item.since,
                server_id: Some(server_id.to_string()),
                workstream_id: item.workstream_id.clone(),
                target: item.target.clone(),
                click_target,
            });
        }
    }

    needs.sort_by(|a, b| {
        cmp_opt_f64(a.since, b.since)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.id.cmp(&b.id))
    });
    running.sort_by(|a, b| cmp_opt_f64(a.since, b.since).then_with(|| a.id.cmp(&b.id)));
    ready.sort_by(|a, b| cmp_opt_f64_desc(a.since, b.since).then_with(|| a.id.cmp(&b.id)));

    (needs, running, ready)
}

pub fn compute_rollup(
    projects: &[WatchProject],
    servers: &[WatchServer],
    total_projects: u32,
) -> WatchRollup {
    let asks = projects.iter().filter(|p| !p.needs.is_empty()).count();
    let cap = asks.clamp(6, 8);
    let collapsed_projects = projects.len().min(cap) as u32;
    let needs: u32 = projects.iter().map(|p| p.needs.len() as u32).sum();
    let running: u32 = projects.iter().map(|p| p.running.len() as u32).sum();
    let ready: u32 = projects.iter().map(|p| p.ready.len() as u32).sum();
    let mut budget = 7u32;
    let collapsed_needs = if running > 0 || ready > 0 {
        needs.min(3)
    } else {
        needs.min(5)
    };
    budget = budget.saturating_sub(collapsed_needs);
    let collapsed_running = if ready > 0 {
        running.min(budget.saturating_sub(ready.min(2)).min(3))
    } else {
        running.min(budget.min(4))
    };
    budget = budget.saturating_sub(collapsed_running);
    let collapsed_ready = ready.min(budget.min(2));
    let planned: u32 = projects.iter().map(|p| p.queue.planned).sum();
    let merging: u32 = projects.iter().map(|p| p.queue.merging).sum();
    let queue_stopped = projects.iter().any(|p| p.queue.stopped);
    let many_servers = servers.len() > 1;
    let connected_count = if servers.is_empty() {
        1
    } else {
        servers
            .iter()
            .filter(|s| s.state == WatchServerState::Connected)
            .count()
    };
    let any_server_connected = connected_count > 0;

    let hero_meta = if many_servers && !any_server_connected {
        if servers
            .iter()
            .all(|s| s.state == WatchServerState::Connecting)
        {
            "Connecting".to_string()
        } else {
            "No servers connected".to_string()
        }
    } else if !many_servers && total_projects == 0 && projects.is_empty() {
        "No projects yet".to_string()
    } else {
        let mut parts = Vec::new();
        if needs == 1 {
            parts.push("1 needs you".to_string());
        } else if needs > 1 {
            parts.push(format!("{needs} need you"));
        }
        if running > 0 {
            parts.push(format!("{running} running"));
        }
        if ready > 0 {
            parts.push(format!("{ready} ready"));
        }
        if parts.is_empty() {
            "Nothing running or waiting".to_string()
        } else {
            parts.join(" · ")
        }
    };

    let needs_collapsed_note = if needs > collapsed_needs {
        format!("All {needs}")
    } else {
        needs.to_string()
    };
    let needs_hidden_note = if needs == 1 {
        "1 needs you".to_string()
    } else {
        format!("{needs} need you")
    };
    let running_collapsed_note = if running > collapsed_running {
        format!("All {running}")
    } else {
        running.to_string()
    };
    let running_hidden_note = format!("{running} running");
    let ready_collapsed_note = if ready > collapsed_ready {
        format!("All {ready}")
    } else {
        ready.to_string()
    };
    let ready_hidden_note = format!("{ready} ready");

    let empty_projects_note = if many_servers && !any_server_connected {
        "None connected".to_string()
    } else {
        "None in 48 hours".to_string()
    };
    let projects_collapsed_note = if projects.is_empty() {
        empty_projects_note.clone()
    } else if (collapsed_projects as usize) < projects.len() {
        format!("All {}", projects.len())
    } else {
        String::new()
    };
    let projects_hidden_note = if projects.is_empty() {
        empty_projects_note
    } else if needs == 1 {
        "1 needs you".to_string()
    } else if needs > 1 {
        format!("{needs} need you")
    } else {
        projects.len().to_string()
    };

    let queue_summary = format_queue_summary(planned, merging, queue_stopped);

    let servers_summary = if many_servers {
        let bad: Vec<&WatchServer> = servers
            .iter()
            .filter(|s| s.state != WatchServerState::Connected)
            .collect();
        if bad.len() > 1 {
            format!("{} of {} not connected", bad.len(), servers.len())
        } else if bad.len() == 1 {
            format!(
                "{}: {}",
                bad[0].name,
                server_state_label(bad[0].state).to_lowercase()
            )
        } else {
            format!("{} connected", servers.len())
        }
    } else {
        String::new()
    };

    let servers_attention = many_servers
        && servers.iter().any(|s| {
            !matches!(
                s.state,
                WatchServerState::Connected | WatchServerState::Connecting
            )
        });

    WatchRollup {
        collapsed_projects,
        collapsed_needs,
        collapsed_running,
        collapsed_ready,
        needs,
        running,
        ready,
        planned,
        merging,
        queue_stopped,
        any_server_connected,
        hero_meta,
        needs_collapsed_note,
        needs_hidden_note,
        running_collapsed_note,
        running_hidden_note,
        ready_collapsed_note,
        ready_hidden_note,
        projects_collapsed_note,
        projects_hidden_note,
        queue_summary,
        servers_summary,
        servers_attention,
    }
}

fn shift_time(ts: Option<f64>, offset: f64) -> Option<f64> {
    ts.map(|t| t + offset)
}

fn normalize_project(
    mut project: WatchProject,
    source: &WatchSourceInput,
    offset: f64,
) -> WatchProject {
    project.server_id = Some(source.id.clone());
    project.server_name = Some(source.name.clone());
    project.show_server = false;
    project.last_active_at = shift_time(project.last_active_at, offset);
    if let Some(headline) = project.headline.as_mut() {
        match headline {
            WatchHeadline::Need { since, .. } | WatchHeadline::Running { since, .. } => {
                *since = shift_time(*since, offset);
            }
            WatchHeadline::Unknown => {}
        }
    }
    for need in &mut project.needs {
        need.since = shift_time(need.since, offset);
        if !source.local {
            need.id = format!("{}:{}", source.id, need.id);
        }
    }
    for run in &mut project.running {
        run.since = shift_time(run.since, offset);
        if !source.local {
            run.id = format!("{}:{}", source.id, run.id);
        }
    }
    for item in &mut project.ready {
        item.since = shift_time(item.since, offset);
        if !source.local {
            item.id = format!("{}:{}", source.id, item.id);
        }
    }
    project.needs.sort_by(|a, b| {
        cmp_opt_f64(a.since, b.since)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.id.cmp(&b.id))
    });
    project.running.sort_by(|a, b| {
        b.lead
            .cmp(&a.lead)
            .then_with(|| cmp_opt_f64(a.since, b.since))
            .then_with(|| a.id.cmp(&b.id))
    });
    project
        .ready
        .sort_by(|a, b| cmp_opt_f64_desc(a.since, b.since).then_with(|| a.id.cmp(&b.id)));
    if project.headline.is_none() {
        project.headline = project_headline(&project.needs, &project.running);
    }
    project
}

pub fn merge_snapshots(sources: &[WatchSourceInput], now_ms: f64) -> WatchSnapshot {
    let mut seen_server_ids: HashSet<String> = HashSet::new();
    let mut servers: Vec<WatchServer> = Vec::with_capacity(sources.len());
    let mut projects: Vec<(usize, usize, bool, WatchProject)> = Vec::new();
    let mut local_server_id: Option<String> = None;
    let mut primary_version = String::new();
    let mut primary_started_at = 0.0;
    let mut connected_count = 0usize;
    let mut all_connected_attended = true;
    let mut any_connected_notify = false;
    let mut total_projects = 0u32;

    for (source_idx, source) in sources.iter().enumerate() {
        let live_snap = if source.state == WatchServerState::Connected {
            source.snapshot.as_ref()
        } else {
            None
        };
        if let Some(snap) = live_snap
            && let Some(sid) = snap.server_id.as_deref()
            && !seen_server_ids.insert(sid.to_string())
        {
            continue;
        }
        let offset = live_snap.map_or(0.0, |snap| {
            source.received_at_ms.unwrap_or(now_ms) - snap.server_now
        });
        let started_at = live_snap.map(|snap| snap.started_at + offset);
        let version = live_snap.map(|snap| snap.server_version.clone());
        let attended = live_snap.is_some_and(|snap| snap.attended);
        let notify = live_snap.is_some_and(|snap| snap.notify);
        let proj_count = live_snap.map_or(0, |snap| snap.total_projects);

        if let Some(snap) = live_snap {
            connected_count += 1;
            all_connected_attended &= snap.attended;
            any_connected_notify |= snap.notify;
            total_projects = total_projects.saturating_add(snap.total_projects);
            if source.local {
                local_server_id = snap.server_id.clone();
                primary_version = snap.server_version.clone();
                primary_started_at = snap.started_at + offset;
            } else if primary_version.is_empty() {
                primary_version = snap.server_version.clone();
                primary_started_at = snap.started_at + offset;
            }
            for (proj_idx, proj) in snap.projects.iter().cloned().enumerate() {
                projects.push((
                    source_idx,
                    proj_idx,
                    source.local,
                    normalize_project(proj, source, offset),
                ));
            }
        }

        let state_label = server_state_label(source.state).to_string();
        let trail = if source.state == WatchServerState::Connected {
            version
                .as_deref()
                .filter(|v| !v.is_empty())
                .map_or_else(|| "Connected".to_string(), |v| format!("v{v}"))
        } else {
            state_label.clone()
        };
        servers.push(WatchServer {
            id: source.id.clone(),
            name: source.name.clone(),
            local: source.local,
            state: source.state,
            state_label,
            trail,
            actionable: server_state_actionable(source.state),
            version,
            started_at,
            attended,
            notify,
            total_projects: proj_count,
            click_target: Some(WatchClickTarget {
                server_id: source.id.clone(),
                project_path: None,
                workstream_id: None,
                target: WatchTargetKind::Server,
            }),
        });
    }

    projects.sort_by(|(sa, pa, _, a), (sb, pb, _, b)| {
        let ba = project_bucket(a);
        let bb = project_bucket(b);
        ba.cmp(&bb)
            .then_with(|| match ba {
                0 => cmp_opt_f64(
                    a.needs.first().and_then(|n| n.since),
                    b.needs.first().and_then(|n| n.since),
                ),
                2 => cmp_opt_f64_desc(a.last_active_at, b.last_active_at),
                _ => Ordering::Equal,
            })
            .then_with(|| sa.cmp(sb))
            .then_with(|| pa.cmp(pb))
            .then_with(|| a.server_id.cmp(&b.server_id))
            .then_with(|| a.path.cmp(&b.path))
    });

    let many_servers = servers.len() > 1;
    let mut name_counts: HashMap<String, usize> = HashMap::new();
    if many_servers {
        for (_, _, _, proj) in &projects {
            *name_counts.entry(proj.name.to_lowercase()).or_insert(0) += 1;
        }
    }

    let projects: Vec<WatchProject> = projects
        .into_iter()
        .map(|(_, _, is_local, mut proj)| {
            if many_servers {
                proj.show_server = !is_local
                    || name_counts
                        .get(&proj.name.to_lowercase())
                        .copied()
                        .unwrap_or(0)
                        > 1;
            }
            fill_project_display(&mut proj);
            proj
        })
        .collect();

    let (needs, running, ready) = build_feed_sections(&projects);
    let rollup = compute_rollup(&projects, &servers, total_projects);

    WatchSnapshot {
        format: WATCH_FORMAT,
        server_id: local_server_id,
        server_version: primary_version,
        server_now: now_ms,
        started_at: primary_started_at,
        attended: connected_count > 0 && all_connected_attended,
        notify: any_connected_notify,
        total_projects,
        rollup,
        servers,
        needs,
        running,
        ready,
        projects,
    }
}
