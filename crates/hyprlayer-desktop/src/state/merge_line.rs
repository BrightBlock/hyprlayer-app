use std::collections::HashMap;
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity, Subscription};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::AppError;
use hyprlayer_core::pr::MergeMethod;
use hyprlayer_core::runtime::projects::BootstrapResult;
use hyprlayer_models::{
    MergeApproval, MergeBlock, MergeEntry, MergeEntryState, MergeHold, MergeJoinPreview, MergeLine,
    MergeLineState, MergePlace, MergeStop, ProjectSource,
};
use hyprlayer_proto::WireError;

use crate::connection::Connection;
use crate::error::UiError;
use crate::events::{self, Topic};
use crate::features::dashboard::fleet::Activity;
use crate::features::dashboard::model::compact_age;
use crate::io::Io;
use crate::query::{Query, fetch};

#[cfg(feature = "test-support")]
use serde_json::{Value, json};

pub fn queue_number(line: &MergeLine, workstream_id: &str) -> Option<u32> {
    line.in_line
        .iter()
        .filter(|e| entry_takes_bar(e, true))
        .position(|e| e.workstream_id == workstream_id)
        .map(|i| i as u32 + 1)
}

pub fn can_move_next(line: &MergeLine, entry: &MergeEntry) -> bool {
    entry.places.next
        && !entry_under_test(entry)
        && !entry_needs_ok(entry)
        && line
            .in_line
            .iter()
            .find(|e| !entry_under_test(e) && !entry_needs_ok(e))
            .is_none_or(|first| first.workstream_id != entry.workstream_id)
}

pub fn has_waiting_entries(lines: &[MergeLine], target: &str) -> bool {
    lines.iter().find(|l| l.target == target).is_some_and(|l| {
        l.in_line
            .iter()
            .any(|e| !entry_under_test(e) && !entry_needs_ok(e))
    })
}

pub fn approve_label(count: usize) -> String {
    match count {
        0 | 1 => "Merge".to_string(),
        2 => "Merge both".to_string(),
        n => format!("Merge all {n}"),
    }
}

pub fn hold_label(hold: MergeHold) -> &'static str {
    match hold {
        MergeHold::GhMissing => "Held: gh not found",
        MergeHold::GhSignedOut => "Held: sign in to gh",
        MergeHold::RateLimited => "Held: rate limited",
        MergeHold::Offline => "Held: offline",
        MergeHold::DiskFull => "Held: disk full",
        MergeHold::OtherServer => "Held: other server",
        MergeHold::NoRemote => "Held: no matching remote",
    }
}

pub fn stop_label(stop: MergeStop, target: &str) -> String {
    match stop {
        MergeStop::TargetChanged => format!("{target} changed"),
        MergeStop::TargetFails => format!("{target} fails its check"),
        MergeStop::CheckBroken => "Check can't run".to_string(),
        MergeStop::GithubQueue => "GitHub's merge queue is on".to_string(),
        MergeStop::CheckChanged => "Check changed".to_string(),
    }
}

pub fn block_label(block: MergeBlock) -> &'static str {
    match block {
        MergeBlock::NeedsReview => "Needs review",
        MergeBlock::ChecksFailing => "Checks failing",
        MergeBlock::Draft => "Draft PR",
        MergeBlock::Behind => "Behind base",
        MergeBlock::WrongBase => "Wrong base",
        MergeBlock::Refused => "Blocked at GitHub",
    }
}

fn checks_failing(names: &str) -> String {
    let label = block_label(MergeBlock::ChecksFailing);
    names
        .lines()
        .next()
        .map_or_else(|| label.to_string(), |name| format!("{label}: {name}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeCardTone {
    Info,
    Ink,
    Warn,
    Ok,
    Bad,
    Dim,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeCardRight {
    Pr(u32),
    Fixing(String),
    Approve {
        project_path: String,
        target: String,
        approval: MergeApproval,
        label: String,
    },
    Resume {
        project_path: String,
        target: String,
        approval: Option<MergeApproval>,
    },
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeCardFoot {
    pub text: String,
    pub more: usize,
    pub detail: Option<String>,
    pub tone: MergeCardTone,
    pub right: MergeCardRight,
    pub detail_trigger: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineRole {
    Active,
    Quiet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineSegment {
    pub role: LineRole,
    pub connect_up: Option<LineRole>,
    pub connect_down: Option<LineRole>,
    pub number: u32,
}

#[derive(Clone, Copy)]
pub struct EntryMatch<'a> {
    pub line: &'a MergeLine,
    pub entry: &'a MergeEntry,
    pub in_line: bool,
    pub line_idx: usize,
    pub entry_idx: usize,
}

pub fn find_entry<'a>(lines: &'a [MergeLine], workstream_id: &str) -> Option<EntryMatch<'a>> {
    lines.iter().enumerate().find_map(|(line_idx, line)| {
        line.in_line
            .iter()
            .enumerate()
            .find(|(_, e)| e.workstream_id == workstream_id)
            .map(|(entry_idx, entry)| EntryMatch {
                line,
                entry,
                in_line: true,
                line_idx,
                entry_idx,
            })
            .or_else(|| {
                line.out
                    .iter()
                    .enumerate()
                    .find(|(_, e)| e.workstream_id == workstream_id)
                    .map(|(entry_idx, entry)| EntryMatch {
                        line,
                        entry,
                        in_line: false,
                        line_idx,
                        entry_idx,
                    })
            })
    })
}

pub fn entry_role(line: &MergeLine, entry: &MergeEntry) -> LineRole {
    if !matches!(line.state, MergeLineState::Running) {
        return LineRole::Quiet;
    }
    match entry.state {
        MergeEntryState::Checking { .. }
        | MergeEntryState::NeedsOk { .. }
        | MergeEntryState::Merging { .. } => LineRole::Active,
        _ => LineRole::Quiet,
    }
}

pub fn entry_under_test(entry: &MergeEntry) -> bool {
    matches!(
        entry.state,
        MergeEntryState::Checking { .. } | MergeEntryState::Merging { .. }
    )
}

pub fn entry_takes_bar(entry: &MergeEntry, in_line: bool) -> bool {
    in_line
        && !matches!(
            entry.state,
            MergeEntryState::Failed { .. }
                | MergeEntryState::Conflict { .. }
                | MergeEntryState::Merged { .. }
                | MergeEntryState::Blocked { .. }
        )
}

pub fn entry_needs_ok(entry: &MergeEntry) -> bool {
    matches!(entry.state, MergeEntryState::NeedsOk { .. })
}

pub fn line_segments(
    entries: &[(Option<&str>, Option<LineRole>)],
    gap: Option<(usize, &str)>,
) -> Vec<Option<LineSegment>> {
    let pair_role = |a: LineRole, b: LineRole| match (a, b) {
        (LineRole::Active, LineRole::Active) => LineRole::Active,
        _ => LineRole::Quiet,
    };
    entries
        .iter()
        .enumerate()
        .map(|(i, &(target, role))| {
            let (target, role) = (target?, role?);
            let prev = match gap {
                Some((g, gt)) if g == i => (gt == target).then_some(LineRole::Quiet),
                _ => i
                    .checked_sub(1)
                    .and_then(|p| entries.get(p))
                    .and_then(|&(pt, pr)| (pt == Some(target)).then_some(pr?)),
            };
            let next = match gap {
                Some((g, gt)) if g == i + 1 => (gt == target).then_some(LineRole::Quiet),
                _ => entries
                    .get(i + 1)
                    .and_then(|&(nt, nr)| (nt == Some(target)).then_some(nr?)),
            };
            Some(LineSegment {
                role,
                connect_up: prev.map(|p| pair_role(p, role)),
                connect_down: next.map(|n| pair_role(role, n)),
                number: 0,
            })
        })
        .collect()
}

pub fn gap_segment(
    entries: &[(Option<&str>, Option<LineRole>)],
    gap_index: usize,
    gap_target: &str,
    number: u32,
) -> LineSegment {
    let connect_up = gap_index
        .checked_sub(1)
        .and_then(|p| entries.get(p))
        .and_then(|&(pt, pr)| (pt == Some(gap_target) && pr.is_some()).then_some(LineRole::Quiet));
    let connect_down = entries
        .get(gap_index)
        .and_then(|&(nt, nr)| (nt == Some(gap_target) && nr.is_some()).then_some(LineRole::Quiet));
    LineSegment {
        role: LineRole::Active,
        connect_up,
        connect_down,
        number,
    }
}

fn failure_foot(state: &MergeEntryState, entry: &MergeEntry, now_ms: f64) -> Option<MergeCardFoot> {
    let right = entry
        .agent_fixing_since
        .map(|s| MergeCardRight::Fixing(format!("fixing {}", compact_age(s, now_ms))))
        .unwrap_or(MergeCardRight::Pr(entry.pr_number));
    match state {
        MergeEntryState::Failed { .. } => Some(MergeCardFoot {
            text: "Check failed".to_string(),
            detail: None,
            tone: MergeCardTone::Bad,
            right,
            more: 0,
            detail_trigger: true,
        }),
        MergeEntryState::Conflict { files, .. } => {
            let text = match files.len() {
                0 => "Conflict".to_string(),
                1 => "Conflict: 1 file".to_string(),
                n => format!("Conflict: {n} files"),
            };
            Some(MergeCardFoot {
                text,
                detail: None,
                tone: MergeCardTone::Bad,
                right,
                more: 0,
                detail_trigger: true,
            })
        }
        MergeEntryState::Blocked { block, detail, .. } => Some(MergeCardFoot {
            text: match block {
                MergeBlock::ChecksFailing => checks_failing(detail),
                _ => block_label(*block).to_string(),
            },
            detail: None,
            tone: MergeCardTone::Warn,
            right,
            more: match block {
                MergeBlock::ChecksFailing => detail.lines().count().saturating_sub(1),
                _ => 0,
            },
            detail_trigger: false,
        }),
        _ => None,
    }
}

pub fn merge_foot(matched: EntryMatch<'_>, now_ms: f64) -> MergeCardFoot {
    let (line, entry) = (matched.line, matched.entry);
    let is_first_in_line = matched.in_line && matched.entry_idx == 0;
    if is_first_in_line {
        match &line.state {
            MergeLineState::CheckingTarget { .. } => {
                return MergeCardFoot {
                    text: format!("Checking {} again", line.target),
                    detail: None,
                    tone: MergeCardTone::Dim,
                    right: MergeCardRight::Pr(entry.pr_number),
                    more: 0,
                    detail_trigger: false,
                };
            }
            MergeLineState::Held { hold, .. } => {
                return MergeCardFoot {
                    text: hold_label(*hold).to_string(),
                    detail: None,
                    tone: MergeCardTone::Warn,
                    right: MergeCardRight::Pr(entry.pr_number),
                    more: 0,
                    detail_trigger: false,
                };
            }
            MergeLineState::Stopped {
                stop: MergeStop::TargetFails,
                ..
            } => {
                return MergeCardFoot {
                    text: stop_label(MergeStop::TargetFails, &line.target),
                    detail: None,
                    tone: MergeCardTone::Bad,
                    right: MergeCardRight::Pr(entry.pr_number),
                    more: 0,
                    detail_trigger: true,
                };
            }
            MergeLineState::Stopped {
                stop,
                detail,
                approval,
                ..
            } => {
                return MergeCardFoot {
                    text: stop_label(*stop, &line.target),
                    detail: (*stop == MergeStop::CheckChanged && !detail.is_empty())
                        .then(|| detail.clone()),
                    tone: MergeCardTone::Bad,
                    right: MergeCardRight::Resume {
                        project_path: line.project_path.clone(),
                        target: line.target.clone(),
                        approval: approval.clone(),
                    },
                    more: 0,
                    detail_trigger: false,
                };
            }
            MergeLineState::Running | MergeLineState::Unknown => {}
        }
    }
    if let Some(foot) = failure_foot(&entry.state, entry, now_ms) {
        return foot;
    }
    match &entry.state {
        MergeEntryState::Waiting { .. } => {
            if let Some(foot) = entry
                .last_failure
                .as_ref()
                .filter(|_| !entry.github_checks_pending)
                .and_then(|failure| failure_foot(failure, entry, now_ms))
            {
                return foot;
            }
            MergeCardFoot {
                text: if entry.github_checks_pending {
                    "GitHub checks".to_string()
                } else {
                    String::new()
                },
                detail: None,
                tone: if entry.github_checks_pending {
                    MergeCardTone::Dim
                } else {
                    MergeCardTone::Ink
                },
                right: MergeCardRight::Pr(entry.pr_number),
                more: 0,
                detail_trigger: false,
            }
        }
        MergeEntryState::Checking { since } => {
            let age = compact_age(*since, now_ms);
            let text = if age == "0m" {
                "Checking".to_string()
            } else {
                format!("Checking {age}")
            };
            MergeCardFoot {
                text,
                detail: None,
                tone: MergeCardTone::Info,
                right: MergeCardRight::Pr(entry.pr_number),
                more: 0,
                detail_trigger: false,
            }
        }
        MergeEntryState::NeedsOk { .. } => {
            let approve = entry
                .group_id
                .as_deref()
                .and_then(|gid| line.groups.iter().find(|g| g.id == gid))
                .filter(|g| g.workstream_ids.first() == Some(&entry.workstream_id))
                .and_then(|g| {
                    g.needs_ok.as_ref().map(|approval| MergeCardRight::Approve {
                        project_path: line.project_path.clone(),
                        target: line.target.clone(),
                        approval: approval.clone(),
                        label: approve_label(g.workstream_ids.len()),
                    })
                });
            MergeCardFoot {
                text: "Needs your OK".to_string(),
                detail: None,
                tone: MergeCardTone::Warn,
                right: approve.unwrap_or(MergeCardRight::Pr(entry.pr_number)),
                more: 0,
                detail_trigger: false,
            }
        }
        MergeEntryState::Merging { .. } => MergeCardFoot {
            text: "Merging".to_string(),
            detail: None,
            tone: MergeCardTone::Ok,
            right: MergeCardRight::Pr(entry.pr_number),
            more: 0,
            detail_trigger: false,
        },
        MergeEntryState::Merged { at } => {
            let age = compact_age(*at, now_ms);
            let text = if age == "0m" {
                "Merged just now".to_string()
            } else {
                format!("Merged {age} ago")
            };
            MergeCardFoot {
                text,
                detail: None,
                tone: MergeCardTone::Ok,
                right: MergeCardRight::Pr(entry.pr_number),
                more: 0,
                detail_trigger: false,
            }
        }
        MergeEntryState::WaitsForBase { base, .. } => MergeCardFoot {
            text: format!("After {}", base.title),
            detail: None,
            tone: MergeCardTone::Dim,
            right: MergeCardRight::Pr(entry.pr_number),
            more: 0,
            detail_trigger: false,
        },
        MergeEntryState::Failed { .. }
        | MergeEntryState::Conflict { .. }
        | MergeEntryState::Blocked { .. } => unreachable!("handled by failure_foot"),
        MergeEntryState::Unknown => MergeCardFoot {
            text: "In merge queue".to_string(),
            detail: None,
            tone: MergeCardTone::Dim,
            right: MergeCardRight::Pr(entry.pr_number),
            more: 0,
            detail_trigger: false,
        },
    }
}

pub fn entry_place_pill(line: &MergeLine, entry: &MergeEntry) -> String {
    let number = queue_number(line, &entry.workstream_id);
    match &entry.state {
        MergeEntryState::Waiting { .. } => {
            number.map_or_else(|| "In the queue".to_string(), |n| format!("Queue {n}"))
        }
        MergeEntryState::Checking { .. } => {
            number.map_or_else(|| "Checking".to_string(), |n| format!("Checking {n}"))
        }
        MergeEntryState::NeedsOk { .. } => "Needs your OK".to_string(),
        MergeEntryState::Merging { .. } => {
            number.map_or_else(|| "Merging".to_string(), |n| format!("Merging {n}"))
        }
        MergeEntryState::WaitsForBase { base, .. } => format!("After {}", base.title),
        MergeEntryState::Blocked { block, .. } => block_label(*block).to_string(),
        MergeEntryState::Merged { .. } => "Merged".to_string(),
        MergeEntryState::Failed { .. } => "Failed".to_string(),
        MergeEntryState::Conflict { .. } => "Conflict".to_string(),
        MergeEntryState::Unknown => "In the queue".to_string(),
    }
}

pub fn current_after_id<'a>(line: &'a MergeLine, workstream_id: &str) -> Option<&'a str> {
    let idx = line
        .in_line
        .iter()
        .position(|e| e.workstream_id == workstream_id)?;
    let prev = idx.checked_sub(1).and_then(|i| line.in_line.get(i))?;
    Some(prev.workstream_id.as_str())
}

pub fn review_sort_key(lines: &[MergeLine], workstream_id: &str) -> (u8, usize, usize) {
    match find_entry(lines, workstream_id) {
        Some(m) if m.in_line => (0, m.line_idx, m.entry_idx),
        Some(m) => (1, m.line_idx, m.entry_idx),
        None => (2, usize::MAX, usize::MAX),
    }
}

pub fn waiting_sort_key(lines: &[MergeLine], workstream_id: &str) -> (u8, usize, usize) {
    match find_entry(lines, workstream_id) {
        Some(m) if m.in_line && entry_needs_ok(m.entry) => (0, m.line_idx, m.entry_idx),
        _ => (1, usize::MAX, usize::MAX),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragSlot {
    pub visual_index: usize,
    pub target: String,
    pub place: MergePlace,
}

pub fn can_drag_card(
    lines: &[MergeLine],
    workstream_id: &str,
    preview: Option<&MergeJoinPreview>,
) -> bool {
    match find_entry(lines, workstream_id) {
        Some(m) if m.in_line => {
            !entry_under_test(m.entry)
                && !entry_needs_ok(m.entry)
                && (m.entry.places.next || !m.entry.places.after.is_empty())
        }
        _ => preview
            .is_some_and(|p| p.refusal.is_none() && (p.places.next || !p.places.after.is_empty())),
    }
}

pub fn legal_drop_slots(
    remaining_review_ids: &[String],
    lines: &[MergeLine],
    dragged_id: &str,
    preview: Option<&MergeJoinPreview>,
) -> Vec<DragSlot> {
    let (target, places) = match find_entry(lines, dragged_id) {
        Some(m) if m.in_line => {
            if entry_under_test(m.entry) || entry_needs_ok(m.entry) {
                return Vec::new();
            }
            (m.line.target.as_str(), &m.entry.places)
        }
        _ => {
            let Some(p) = preview.filter(|p| p.refusal.is_none()) else {
                return Vec::new();
            };
            (p.target.as_str(), &p.places)
        }
    };
    let line = lines.iter().find(|l| l.target == target);
    let mut slots = Vec::new();
    if places.next {
        let first_waiting_pos = line.map_or(0, |line| {
            remaining_review_ids
                .iter()
                .position(|id| {
                    line.in_line
                        .iter()
                        .find(|e| e.workstream_id == *id)
                        .is_some_and(|e| !entry_under_test(e))
                })
                .unwrap_or_else(|| {
                    remaining_review_ids
                        .iter()
                        .rposition(|id| line.in_line.iter().any(|e| e.workstream_id == *id))
                        .map_or(0, |last| last + 1)
                })
        });
        slots.push(DragSlot {
            visual_index: first_waiting_pos,
            target: target.to_string(),
            place: MergePlace::Next,
        });
    }
    for after_id in &places.after {
        if let Some(pos) = remaining_review_ids.iter().position(|id| id == after_id) {
            let visual_index = pos + 1;
            if !slots.iter().any(|s| s.visual_index == visual_index) {
                slots.push(DragSlot {
                    visual_index,
                    target: target.to_string(),
                    place: MergePlace::After {
                        workstream_id: after_id.clone(),
                    },
                });
            }
        }
    }
    slots.sort_by_key(|s| s.visual_index);
    slots
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarMergeChip {
    Waiting(u32),
    Checking(u32),
    Merging(u32),
}

impl SidebarMergeChip {
    pub fn label(self) -> String {
        match self {
            Self::Waiting(n) => format!("MERGE {n}"),
            Self::Checking(n) => format!("CHECKING {n}"),
            Self::Merging(n) => format!("MERGING {n}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarBadge {
    NeedsYou,
    Failed,
    Working,
    Merge(SidebarMergeChip),
    Background,
    Finished,
}

impl SidebarBadge {
    pub fn running(self) -> bool {
        matches!(self, Self::Working | Self::Background)
    }
}

pub fn entry_needs_user(matched: EntryMatch<'_>) -> Option<&'static str> {
    if !matched.in_line {
        return None;
    }
    if entry_needs_ok(matched.entry) {
        return Some("Merge");
    }
    if matched.entry_idx == 0 && matches!(matched.line.state, MergeLineState::Stopped { .. }) {
        return Some("Resume");
    }
    None
}

pub fn resolve_sidebar_status(
    activity: Option<Activity>,
    ask: Option<String>,
    matched: Option<EntryMatch<'_>>,
) -> Option<(SidebarBadge, Option<String>)> {
    if activity == Some(Activity::NeedsYou) {
        return Some((SidebarBadge::NeedsYou, ask));
    }
    if let Some(label) = matched.and_then(entry_needs_user) {
        return Some((SidebarBadge::NeedsYou, Some(label.to_string())));
    }
    if activity == Some(Activity::Error) {
        return Some((SidebarBadge::Failed, None));
    }
    if let Some(m) = matched
        && matches!(
            m.entry.state,
            MergeEntryState::Failed { .. } | MergeEntryState::Conflict { .. }
        )
    {
        return if activity == Some(Activity::Working) || m.entry.agent_fixing_since.is_some() {
            Some((SidebarBadge::Working, None))
        } else {
            Some((SidebarBadge::Failed, None))
        };
    }
    if activity == Some(Activity::Working) {
        return Some((SidebarBadge::Working, None));
    }
    if let Some(m) = matched
        && m.in_line
        && let Some(place) = queue_number(m.line, &m.entry.workstream_id)
    {
        match m.entry.state {
            MergeEntryState::Waiting { .. } | MergeEntryState::WaitsForBase { .. } => {
                return Some((SidebarBadge::Merge(SidebarMergeChip::Waiting(place)), None));
            }
            MergeEntryState::Checking { .. } => {
                return Some((SidebarBadge::Merge(SidebarMergeChip::Checking(place)), None));
            }
            MergeEntryState::Merging { .. } => {
                return Some((SidebarBadge::Merge(SidebarMergeChip::Merging(place)), None));
            }
            _ => {}
        }
    }
    match activity {
        Some(Activity::Background) => Some((SidebarBadge::Background, None)),
        Some(Activity::Review) => Some((SidebarBadge::Finished, None)),
        _ => None,
    }
}

#[cfg(feature = "test-support")]
#[derive(Default)]
pub struct TestMergeState {
    pub enabled: bool,
    pub lines: HashMap<String, Vec<MergeLine>>,
    pub previews: HashMap<String, MergeJoinPreview>,
    pub methods: HashMap<String, MergeMethod>,
    pub refuse_next: Option<UiError>,
    pub actions: Vec<Value>,
}

type LineQuerySlot = (Entity<Query<String, Vec<MergeLine>>>, Subscription);

pub struct JoinRequest {
    pub workstream_id: String,
    pub title: String,
    pub pr_number: u32,
    pub place: MergePlace,
    pub method: Option<MergeMethod>,
}

pub struct MergeLines {
    connection: Entity<Connection>,
    io: Io,
    bootstrap: Entity<Query<(), BootstrapResult>>,
    supported: bool,
    queries: HashMap<String, LineQuerySlot>,
    #[cfg(feature = "test-support")]
    test_state: Option<TestMergeState>,
    _subscriptions: Vec<Subscription>,
}

async fn fetch_project_lines(
    client: Arc<RpcClient>,
    project_path: String,
) -> Result<Vec<MergeLine>, WireError> {
    if !client.server_features().merge_line {
        return Ok(Vec::new());
    }
    // server-compat: gated on merge_line
    client.list_merge_lines(project_path).await
}

fn unavailable() -> WireError {
    AppError::server_unavailable_with(
        "This Hyprlayer server doesn't support merge queues yet.",
        "Update it from the Hyprlayer server panel.",
    )
    .into()
}

pub async fn rpc_preview_join(
    client: Arc<RpcClient>,
    workstream_id: String,
) -> Result<Option<MergeJoinPreview>, WireError> {
    if !client.server_features().merge_line {
        return Ok(None);
    }
    // server-compat: gated on merge_line
    client.preview_merge_join(workstream_id).await.map(Some)
}

pub async fn rpc_get_method(
    client: Arc<RpcClient>,
    project_path: String,
) -> Result<MergeMethod, WireError> {
    if !client.server_features().merge_line {
        return Err(unavailable());
    }
    // server-compat: gated on merge_line
    client.get_merge_method(project_path).await
}

pub async fn rpc_set_method(
    client: Arc<RpcClient>,
    project_path: String,
    method: MergeMethod,
) -> Result<(), WireError> {
    if !client.server_features().merge_line {
        return Err(unavailable());
    }
    // server-compat: gated on merge_line
    client.set_merge_method(project_path, method).await
}

pub async fn rpc_join(
    client: Arc<RpcClient>,
    workstream_id: String,
    place: MergePlace,
    method: Option<MergeMethod>,
) -> Result<MergeLine, WireError> {
    if !client.server_features().merge_line {
        return Err(unavailable());
    }
    // server-compat: gated on merge_line
    client.join_merge_line(workstream_id, place, method).await
}

pub async fn rpc_move(
    client: Arc<RpcClient>,
    workstream_id: String,
    place: MergePlace,
) -> Result<MergeLine, WireError> {
    if !client.server_features().merge_line {
        return Err(unavailable());
    }
    // server-compat: gated on merge_line
    client.move_merge_entry(workstream_id, place).await
}

pub async fn rpc_take_out(
    client: Arc<RpcClient>,
    workstream_id: String,
) -> Result<MergeLine, WireError> {
    if !client.server_features().merge_line {
        return Err(unavailable());
    }
    // server-compat: gated on merge_line
    client.take_out_merge_entry(workstream_id).await
}

pub async fn rpc_approve(
    client: Arc<RpcClient>,
    project: String,
    target: String,
    approval: MergeApproval,
) -> Result<MergeLine, WireError> {
    if !client.server_features().merge_line {
        return Err(unavailable());
    }
    // server-compat: gated on merge_line
    client.approve_merge_group(project, target, approval).await
}

pub async fn rpc_resume(
    client: Arc<RpcClient>,
    project: String,
    target: String,
    approval: Option<MergeApproval>,
) -> Result<MergeLine, WireError> {
    if !client.server_features().merge_line {
        return Err(unavailable());
    }
    // server-compat: gated on merge_line
    client.resume_merge_line(project, target, approval).await
}

impl MergeLines {
    pub fn new(
        connection: Entity<Connection>,
        io: Io,
        bootstrap: Entity<Query<(), BootstrapResult>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&bootstrap, |this, _, cx| {
                this.sync_projects(cx);
                cx.notify();
            }),
            cx.observe(&connection, |this, _, cx| {
                this.sync_projects(cx);
                cx.notify();
            }),
        ];
        let supported = connection.read(cx).merge_line_supported();
        let mut this = Self {
            connection,
            io,
            bootstrap,
            supported,
            queries: HashMap::new(),
            #[cfg(feature = "test-support")]
            test_state: None,
            _subscriptions: subscriptions,
        };
        this.sync_projects(cx);
        this
    }

    pub fn enabled(&self, _cx: &App) -> bool {
        #[cfg(feature = "test-support")]
        if let Some(test) = &self.test_state {
            return test.enabled;
        }
        self.supported
    }

    pub fn connected(&self, cx: &App) -> bool {
        self.connection.read(cx).client().is_some()
    }

    fn sync_projects(&mut self, cx: &mut Context<Self>) {
        if let Some(client) = self.connection.read(cx).client() {
            self.supported = client.server_features().merge_line;
            if !self.supported {
                self.queries.clear();
                return;
            }
        } else if !self.supported {
            return;
        }
        let Some(bootstrap) = self.bootstrap.read(cx).last() else {
            return;
        };
        let wanted: Vec<String> = bootstrap
            .projects
            .iter()
            .filter(|p| p.source != ProjectSource::Folder)
            .map(|p| p.path.clone())
            .collect();
        self.queries.retain(|path, _| wanted.contains(path));
        for path in wanted {
            if self.queries.contains_key(&path) {
                continue;
            }
            let (connection, io) = (self.connection.clone(), self.io.clone());
            let read = fetch(|c: Arc<RpcClient>, path: String| fetch_project_lines(c, path));
            let scope_path = path.clone();
            let query = cx.new(|cx| {
                Query::new(path.clone(), &[Topic::MergeLine], read, connection, io, cx)
                    .with_scope(events::for_project(scope_path))
            });
            let observed = cx.observe(&query, |_, _, cx| cx.notify());
            self.queries.insert(path, (query, observed));
        }
    }

    pub fn lines_for<'a>(&'a self, project: &str, cx: &'a App) -> &'a [MergeLine] {
        #[cfg(feature = "test-support")]
        if let Some(test) = &self.test_state {
            if !test.enabled {
                return &[];
            }
            return test.lines.get(project).map_or(&[][..], Vec::as_slice);
        }
        if !self.supported {
            return &[];
        }
        self.queries
            .get(project)
            .and_then(|(q, _)| q.read(cx).last())
            .map_or(&[][..], Vec::as_slice)
    }

    pub fn entry_for<'a>(
        &'a self,
        project: &str,
        workstream_id: &str,
        cx: &'a App,
    ) -> Option<EntryMatch<'a>> {
        find_entry(self.lines_for(project, cx), workstream_id)
    }

    pub fn apply_line(&mut self, line: MergeLine, cx: &mut Context<Self>) {
        #[cfg(feature = "test-support")]
        if let Some(test) = &mut self.test_state {
            let list = test.lines.entry(line.project_path.clone()).or_default();
            if let Some(existing) = list.iter_mut().find(|l| l.target == line.target) {
                *existing = line;
            } else {
                list.push(line);
            }
            cx.notify();
            return;
        }
        if !self.queries.contains_key(&line.project_path) {
            self.sync_projects(cx);
        }
        if let Some((query, _)) = self.queries.get(&line.project_path) {
            let mut next = query.read(cx).last().cloned().unwrap_or_default();
            if let Some(existing) = next.iter_mut().find(|l| l.target == line.target) {
                *existing = line;
            } else {
                next.push(line);
            }
            query.update(cx, |q, cx| q.set(next, cx));
            cx.notify();
        }
    }

    pub fn invalidate_project(&mut self, project_path: &str, cx: &mut Context<Self>) {
        if let Some((query, _)) = self.queries.get(project_path) {
            query.update(cx, |q, cx| q.invalidate(cx));
        }
        cx.notify();
    }

    pub fn join(
        &mut self,
        req: JoinRequest,
        done: impl FnOnce(Result<MergeLine, UiError>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let JoinRequest {
            workstream_id,
            title,
            pr_number,
            place,
            method,
        } = req;
        #[cfg(feature = "test-support")]
        {
            let payload = json!({
                "workstreamId": workstream_id,
                "place": place,
                "method": method,
            });
            let (ws, title_c, place_c) = (workstream_id.clone(), title.clone(), place.clone());
            if let Some(res) = self.test_mutate(
                "join",
                payload,
                move |test| join_in_test_state(test, &ws, &title_c, pr_number, &place_c, method),
                cx,
            ) {
                let done = done;
                cx.spawn(async move |_, cx| {
                    cx.update(|cx| done(res, cx));
                })
                .detach();
                return;
            }
        }
        let _ = (title, pr_number);
        self.run_mutation(
            None,
            move |c| rpc_join(c, workstream_id, place, method),
            done,
            cx,
        );
    }

    pub fn move_entry(
        &mut self,
        workstream_id: String,
        place: MergePlace,
        done: impl FnOnce(Result<MergeLine, UiError>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "test-support")]
        {
            let payload = json!({ "workstreamId": workstream_id, "place": place });
            let (ws, place_c) = (workstream_id.clone(), place.clone());
            if let Some(res) = self.test_mutate(
                "move",
                payload,
                move |test| {
                    for lines in test.lines.values_mut() {
                        for line in lines.iter_mut() {
                            if move_in_test_line(line, &ws, &place_c) {
                                return Some(line.clone());
                            }
                        }
                    }
                    None
                },
                cx,
            ) {
                cx.spawn(async move |_, cx| {
                    cx.update(|cx| done(res, cx));
                })
                .detach();
                return;
            }
        }
        self.run_mutation(None, move |c| rpc_move(c, workstream_id, place), done, cx);
    }

    pub fn take_out(
        &mut self,
        workstream_id: String,
        done: impl FnOnce(Result<MergeLine, UiError>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "test-support")]
        {
            let payload = json!({ "workstreamId": workstream_id });
            let ws = workstream_id.clone();
            if let Some(res) = self.test_mutate(
                "take_out",
                payload,
                move |test| {
                    for lines in test.lines.values_mut() {
                        for line in lines.iter_mut() {
                            if let Some(idx) =
                                line.in_line.iter().position(|e| e.workstream_id == ws)
                            {
                                line.in_line.remove(idx);
                                renumber_waiting(line);
                                return Some(line.clone());
                            }
                        }
                    }
                    None
                },
                cx,
            ) {
                cx.spawn(async move |_, cx| {
                    cx.update(|cx| done(res, cx));
                })
                .detach();
                return;
            }
        }
        self.run_mutation(None, move |c| rpc_take_out(c, workstream_id), done, cx);
    }

    pub fn approve(
        &mut self,
        project_path: String,
        target: String,
        approval: MergeApproval,
        done: impl FnOnce(Result<MergeLine, UiError>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "test-support")]
        {
            let payload = json!({
                "projectPath": project_path,
                "target": target,
                "approval": approval,
            });
            let (proj, tgt, tok) = (project_path.clone(), target.clone(), approval.clone());
            if let Some(res) = self.test_mutate(
                "approve",
                payload,
                move |test| {
                    let lines = test.lines.get_mut(&proj)?;
                    let line = lines.iter_mut().find(|l| l.target == tgt)?;
                    let ids: Vec<String> = line
                        .groups
                        .iter()
                        .find(|g| g.needs_ok.as_ref() == Some(&tok))
                        .map(|g| g.workstream_ids.clone())
                        .unwrap_or_default();
                    for g in &mut line.groups {
                        if g.needs_ok.as_ref() == Some(&tok) {
                            g.needs_ok = None;
                        }
                    }
                    for entry in &mut line.in_line {
                        if ids.contains(&entry.workstream_id) {
                            entry.state = MergeEntryState::Merging { since: 0.0 };
                        }
                    }
                    Some(line.clone())
                },
                cx,
            ) {
                cx.spawn(async move |_, cx| {
                    cx.update(|cx| done(res, cx));
                })
                .detach();
                return;
            }
        }
        let refresh_project = project_path.clone();
        self.run_mutation(
            Some(refresh_project),
            move |c| rpc_approve(c, project_path, target, approval),
            done,
            cx,
        );
    }

    pub fn resume(
        &mut self,
        project_path: String,
        target: String,
        approval: Option<MergeApproval>,
        done: impl FnOnce(Result<MergeLine, UiError>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "test-support")]
        {
            let payload = json!({
                "projectPath": project_path,
                "target": target,
                "approval": approval,
            });
            let (proj, tgt, tok) = (project_path.clone(), target.clone(), approval.clone());
            let mut outdated = false;
            let res = self.test_mutate(
                "resume",
                payload,
                |test| {
                    let lines = test.lines.get_mut(&proj)?;
                    let line = lines.iter_mut().find(|l| l.target == tgt)?;
                    if let MergeLineState::Stopped {
                        stop: MergeStop::CheckChanged,
                        approval: expected,
                        ..
                    } = &line.state
                        && expected.as_ref() != tok.as_ref()
                    {
                        outdated = true;
                        return None;
                    }
                    line.state = MergeLineState::Running;
                    Some(line.clone())
                },
                cx,
            );
            if outdated {
                let err = UiError {
                    code: "merge_approval_outdated".into(),
                    message: "The check command changed again.".into(),
                    remedy: Some("Look at the queue again.".into()),
                };
                cx.spawn(async move |_, cx| {
                    cx.update(|cx| done(Err(err), cx));
                })
                .detach();
                return;
            }
            if let Some(res) = res {
                cx.spawn(async move |_, cx| {
                    cx.update(|cx| done(res, cx));
                })
                .detach();
                return;
            }
        }
        let refresh_project = project_path.clone();
        self.run_mutation(
            Some(refresh_project),
            move |c| rpc_resume(c, project_path, target, approval),
            done,
            cx,
        );
    }

    fn run_mutation<Fut>(
        &self,
        refresh_on_outdated: Option<String>,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(Result<MergeLine, UiError>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) where
        Fut: Future<Output = Result<MergeLine, WireError>> + Send + 'static,
    {
        let client = self.connection.read(cx).client();
        let landed = self.io.spawn(async move {
            match client {
                Some(client) => call(client).await.map_err(UiError::from),
                None => Err(UiError::disconnected()),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = landed.await.unwrap_or_else(|_| Err(UiError::cancelled()));
            cx.update(|cx| {
                match &result {
                    Ok(line) => {
                        let _ = this.update(cx, |this, cx| this.apply_line(line.clone(), cx));
                    }
                    Err(err) if err.code == "merge_approval_outdated" => {
                        if let Some(project) = refresh_on_outdated {
                            let _ = this.update(cx, |this, cx| {
                                this.invalidate_project(&project, cx);
                            });
                        }
                    }
                    Err(_) => {}
                }
                done(result, cx);
            });
        })
        .detach();
    }

    #[cfg(feature = "test-support")]
    pub fn set_test_state(&mut self, state: Option<TestMergeState>, cx: &mut Context<Self>) {
        self.test_state = state;
        cx.notify();
    }

    #[cfg(feature = "test-support")]
    pub fn update_test_state(
        &mut self,
        f: impl FnOnce(&mut TestMergeState),
        cx: &mut Context<Self>,
    ) {
        let state = self.test_state.get_or_insert_with(TestMergeState::default);
        f(state);
        cx.notify();
    }

    #[cfg(feature = "test-support")]
    pub fn test_preview(&self, workstream_id: &str) -> Option<MergeJoinPreview> {
        self.test_state
            .as_ref()
            .filter(|t| t.enabled)
            .and_then(|t| t.previews.get(workstream_id).cloned())
    }

    #[cfg(feature = "test-support")]
    pub fn test_method(&self, project: &str) -> Option<MergeMethod> {
        self.test_state.as_ref().filter(|t| t.enabled).map(|t| {
            t.methods
                .get(project)
                .copied()
                .unwrap_or(MergeMethod::Squash)
        })
    }

    #[cfg(feature = "test-support")]
    pub fn test_set_method(
        &mut self,
        project: &str,
        method: MergeMethod,
        cx: &mut Context<Self>,
    ) -> Option<Result<(), UiError>> {
        let test = self.test_state.as_mut().filter(|t| t.enabled)?;
        test.actions
            .push(json!({ "op": "set_merge_method", "project": project, "method": method }));
        if let Some(err) = test.refuse_next.take() {
            return Some(Err(err));
        }
        test.methods.insert(project.to_string(), method);
        cx.notify();
        Some(Ok(()))
    }

    #[cfg(feature = "test-support")]
    pub fn test_mutate(
        &mut self,
        op: &str,
        payload: Value,
        mutate: impl FnOnce(&mut TestMergeState) -> Option<MergeLine>,
        cx: &mut Context<Self>,
    ) -> Option<Result<MergeLine, UiError>> {
        let test = self.test_state.as_mut().filter(|t| t.enabled)?;
        test.actions.push(json!({ "op": op, "payload": payload }));
        if let Some(err) = test.refuse_next.take() {
            return Some(Err(err));
        }
        let line = mutate(test)?;
        cx.notify();
        Some(Ok(line))
    }

    #[cfg(feature = "test-support")]
    pub fn test_actions(&self) -> Vec<Value> {
        self.test_state
            .as_ref()
            .map(|t| t.actions.clone())
            .unwrap_or_default()
    }
}

pub fn number_waiting(line: &mut MergeLine) {
    let numbered = line.in_line.iter_mut().filter(|e| entry_takes_bar(e, true));
    for (idx, entry) in numbered.enumerate() {
        if let MergeEntryState::Waiting { place: p } = &mut entry.state {
            *p = idx as u32 + 1;
        }
    }
}

pub fn renumber_waiting(line: &mut MergeLine) {
    number_waiting(line);
    let waiting_ids: Vec<String> = line
        .in_line
        .iter()
        .filter(|e| !entry_under_test(e) && !entry_needs_ok(e))
        .map(|e| e.workstream_id.clone())
        .collect();
    for entry in &mut line.in_line {
        if entry_under_test(entry) || entry_needs_ok(entry) {
            entry.places.next = false;
            entry.places.after.clear();
        } else {
            entry.places.next = true;
            entry.places.after = waiting_ids
                .iter()
                .filter(|id| *id != &entry.workstream_id)
                .cloned()
                .collect();
        }
    }
}

#[cfg(feature = "test-support")]
fn join_in_test_state(
    test: &mut TestMergeState,
    workstream_id: &str,
    title: &str,
    pr_number: u32,
    place: &MergePlace,
    method: Option<MergeMethod>,
) -> Option<MergeLine> {
    let preview = test.previews.get(workstream_id).cloned();
    let target = preview
        .as_ref()
        .map_or_else(|| "main".to_string(), |p| p.target.clone());
    let method = method
        .or_else(|| preview.as_ref().map(|p| p.method))
        .unwrap_or(MergeMethod::Squash);
    let line = test
        .lines
        .values_mut()
        .flat_map(|v| v.iter_mut())
        .find(|l| l.target == target)?;
    let prior = line
        .out
        .iter()
        .position(|e| e.workstream_id == workstream_id)
        .map(|idx| line.out.remove(idx))
        .and_then(|old| {
            matches!(
                old.state,
                MergeEntryState::Failed { .. }
                    | MergeEntryState::Conflict { .. }
                    | MergeEntryState::Blocked { .. }
            )
            .then_some(old.state)
        });
    if !line
        .in_line
        .iter()
        .any(|e| e.workstream_id == workstream_id)
    {
        line.in_line.push(MergeEntry {
            workstream_id: workstream_id.to_string(),
            title: title.to_string(),
            pr_number,
            pr_url: String::new(),
            method,
            state: MergeEntryState::Waiting { place: 1 },
            group_id: None,
            stacked_on: None,
            places: Default::default(),
            agent_fixing_since: None,
            github_checks_pending: false,
            last_failure: prior,
        });
    }
    move_in_test_line(line, workstream_id, place);
    Some(line.clone())
}

pub fn move_in_test_line(line: &mut MergeLine, workstream_id: &str, place: &MergePlace) -> bool {
    let Some(idx) = line
        .in_line
        .iter()
        .position(|e| e.workstream_id == workstream_id)
    else {
        return false;
    };
    let entry = line.in_line.remove(idx);
    let insert_at = match place {
        MergePlace::Back => line.in_line.len(),
        MergePlace::Next => line
            .in_line
            .iter()
            .position(|e| !entry_under_test(e) && !entry_needs_ok(e))
            .unwrap_or(line.in_line.len()),
        MergePlace::After {
            workstream_id: after,
        } => line
            .in_line
            .iter()
            .position(|e| e.workstream_id == *after)
            .map_or(line.in_line.len(), |p| p + 1),
    };
    line.in_line.insert(insert_at, entry);
    renumber_waiting(line);
    true
}
