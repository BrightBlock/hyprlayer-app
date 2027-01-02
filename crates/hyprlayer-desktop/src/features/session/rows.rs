//! The transcript's row models: `TranscriptView.tsx`'s `ItemList` as a pure fold from items to
//! the rows the list mounts (visibility, read/search folding, subagents, plan and review cards).
//! GPUI-free, so the E2E builds the same rows from an independent fold and compares.

use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use hyprlayer_client::session::transcript::{
    Attachment, ItemKind, PermissionDecision, ToolResult, TranscriptItem,
};
use hyprlayer_core::Stage;
use hyprlayer_core::models::ActionCount;
use hyprlayer_core::models::session::{ClientRef, CutBy, ExitOutcome};
use hyprlayer_core::tool_actions::tally;
use hyprlayer_models::{LeadMessage, LeadMessageReceipt, LeadMessageState};
use regex::Regex;
use serde::Serialize;

use super::background;
use super::subagents::{self, Left, Lines};
use super::tools::{self, Naming, ResultLine, SentMessage};

/// `TAIL_ITEMS` in `TranscriptView.tsx`: the newest top-level items a session opens on.
pub const TAIL_ITEMS: usize = 120;
/// `EARLIER_ITEMS`: how many more each "show earlier" mounts.
pub const EARLIER_ITEMS: usize = 120;

pub const GOAL_PROMPT: &str = "hyprlayer:goal";
pub const REVIEW_PROMPT: &str = "hyprlayer:review";
pub const INLINE_PLAN_KEY: &str = "inline";

/// What a fold reads besides the items.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    pub self_id: Option<&'a str>,
    /// A turn is running or held on a prompt (`isBusy`).
    pub busy: bool,
    pub naming: Naming<'a>,
    pub harness_label: &'a str,
    pub auth_open: Option<&'a str>,
    /// A compaction is running: its pending line ends the transcript.
    pub compacting: bool,
    /// The calls whose subagents the composer's drawer owns.
    pub agents: Option<&'a Lines>,
    pub letters: Option<Letters<'a>>,
    pub replaced: bool,
}

pub type Letters<'a> = &'a dyn Fn(&LeadMessageReceipt) -> Option<LeadMessage>;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    /// The first item the row shows; the tracker id is `row:<id>`.
    pub id: String,
    #[serde(flatten)]
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Body {
    User(User),
    /// A goal iteration's prompt, folded to a divider; the id finds its iteration in the goal.
    GoalIteration {
        text: String,
        /// Its iteration's `client_message_id`, whose count, time and spend the divider reads.
        client_message_id: Option<String>,
    },
    Assistant {
        text: String,
        streaming: bool,
        /// The sign-in card shows under it.
        auth_prompt: bool,
    },
    Thinking {
        text: String,
    },
    Skill {
        name: String,
        body: Option<String>,
        /// A Skill tool call, spaced as a tool (`gapForKinds`); a skill item is not.
        tool: bool,
    },
    Tool(Tool),
    Group {
        label: String,
        /// A read/search run, labelled in `ink-dim`; a plain run's label is `ink`, weight 500.
        explored: bool,
        running: bool,
        failed: usize,
        asking: bool,
        members: Vec<Row>,
    },
    Subagent {
        tool: Tool,
        tools: usize,
        running: bool,
        children: Vec<Row>,
    },
    /// A finished subagent's one line, which opens on its calls and result.
    Agent {
        left: Left,
        tool: Tool,
        children: Vec<Row>,
    },
    Plan(Plan),
    Permission(Permission),
    Error {
        detail: String,
        raw: String,
    },
    Compact {
        label: String,
        summary: Option<String>,
    },
    /// `BoundaryDivider`: a rewind or a relaunch the user should see.
    Divider {
        label: String,
    },
    Sent(Sent),
    Started {
        by: StartedBy,
        label: String,
        detail: Option<String>,
    },
    NativeContinuation {
        lead: String,
        reason: String,
    },
    Exit {
        label: String,
        bad: bool,
        remedy: Option<String>,
        stderr: Option<String>,
        auth_prompt: bool,
        cut_off: bool,
    },
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StartedBy {
    Wakeup,
    Task,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sent {
    pub label: String,
    pub text: String,
    pub delivery: Delivery,
    pub result: Option<ToolResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Delivery {
    Asking,
    Sending,
    WaitingForReply,
    Queued,
    Held,
    Sent,
    NotSent { why: String },
    Failed { why: String },
    Unknown,
}

impl Delivery {
    fn of(message: &SentMessage, result: Option<&ToolResult>, busy: bool) -> Self {
        let Some(result) = result else {
            return match (busy, message.waits) {
                (false, _) => Self::Unknown,
                (true, true) => Self::WaitingForReply,
                (true, false) => Self::Sending,
            };
        };
        let answer = answer_text(&result.content);
        let refused = serde_json::from_str::<serde_json::Value>(&answer)
            .ok()
            .filter(|v| v.get("success") == Some(&false.into()))
            .map(|v| v["message"].as_str().unwrap_or_default().to_string())
            .or_else(|| result.is_error.then(|| answer.clone()));
        let refused = refused
            .map(|why| tools::result_line("", "", &why, true).text)
            .map(|why| tools::plain_refusal(&why).to_string());
        match refused {
            Some(why) if message.waits => Self::Failed { why },
            Some(why) => Self::NotSent { why },
            None if !message.waits && answer.trim_matches('"') == "queued" => Self::Queued,
            None => Self::Sent,
        }
    }

    fn of_letter(state: LeadMessageState, reason: Option<&str>) -> Self {
        match state {
            LeadMessageState::Waiting => Self::Asking,
            LeadMessageState::Sending | LeadMessageState::Delivered => Self::Sent,
            LeadMessageState::Declined => Self::NotSent {
                why: reason.unwrap_or("you declined it").to_string(),
            },
        }
    }

    pub fn running(&self) -> bool {
        matches!(self, Self::Sending | Self::WaitingForReply)
    }

    pub fn words(&self) -> Option<&'static str> {
        Some(match self {
            Self::Asking => "waiting for approval",
            Self::Sending => "sending",
            Self::WaitingForReply => "waiting for its reply",
            Self::Queued => "queued until it is idle",
            Self::Held => "held by the receiver",
            Self::Sent => "sent",
            Self::NotSent { .. } => "not sent",
            Self::Failed { .. } => "failed",
            Self::Unknown => return None,
        })
    }

    pub fn why(&self) -> Option<&str> {
        match self {
            Self::NotSent { why } | Self::Failed { why } => Some(why),
            _ => None,
        }
    }
}

// WHY: codex hands on an MCP call's whole result object, where the others give its text.
fn answer_text(content: &str) -> String {
    serde_json::from_str::<serde_json::Value>(content)
        .ok()
        .and_then(|v| v["content"][0]["text"].as_str().map(str::to_string))
        .unwrap_or_else(|| content.to_string())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub text: String,
    /// Shown when not the general stage.
    pub stage: Option<String>,
    pub attachments: Vec<Attachment>,
    pub prompt: Option<String>,
    /// The other device that sent it.
    pub from: Option<String>,
    pub review: Option<Review>,
    pub incoming: Option<Incoming>,
    pub can_rewind: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub tool_use_id: String,
    pub name: String,
    pub label: String,
    pub file: Option<String>,
    /// True when an Edit's or MultiEdit's diff is available on hover over its file card.
    pub has_diff: bool,
    pub args: String,
    pub status: Status,
    /// The collapsed `⎿` line.
    pub line: Option<ResultLine>,
    /// Raw JSON input; pretty-printed lazily when the tool row expands.
    pub input: String,
    pub skill_body: Option<String>,
    /// Shown when expanded; a Skill's result is its instructions, so it has none.
    pub result: Option<ToolResult>,
}

impl Tool {
    pub fn pretty_input(&self, naming: Naming) -> String {
        if self.input.is_empty() || self.input == "{}" {
            String::new()
        } else {
            tools::pretty_input(&self.name, &self.input, naming)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Running,
    Done,
    Failed,
    /// No result, and no turn running to produce one.
    Pending,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub tool_use_id: String,
    /// A plan doc's path, or `inline`.
    pub key: String,
    pub title: String,
    pub superseded: bool,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Ask {
    Open,
    Denied,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Permission {
    pub request_id: String,
    /// The raw name `allow_for_session` takes.
    pub tool_name: String,
    pub label: String,
    pub summary: String,
    pub file: Option<String>,
    pub ask: Ask,
    pub always_ask: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub viewed: u32,
    pub files: u32,
    pub count: u32,
    pub summary: Option<String>,
    pub items: Vec<ReviewItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewItem {
    pub path: String,
    pub line: u32,
    pub body: String,
}

/// `parseIncomingMessage`: a message from an agent, a wake, or Hyprlayer itself.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Incoming {
    pub kind: IncomingKind,
    pub title: String,
    pub body: String,
    /// The header's ids, for the title's tooltip.
    pub ids: Vec<String>,
    pub links: Vec<IncomingLink>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IncomingKind {
    Wake,
    Agent,
    Hyprlayer,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum IncomingLink {
    Pr {
        label: String,
        url: String,
    },
    /// A session, terminal or agent, opened by its id.
    Agent {
        label: String,
        id: String,
    },
}

impl IncomingLink {
    pub fn label(&self) -> &str {
        match self {
            Self::Pr { label, .. } | Self::Agent { label, .. } => label,
        }
    }
}

impl Row {
    pub fn kind(&self) -> &'static str {
        match &self.body {
            Body::User(_) => "user",
            Body::GoalIteration { .. } => "goalIteration",
            Body::Assistant { .. } => "assistant",
            Body::Thinking { .. } => "thinking",
            Body::Skill { .. } => "skill",
            Body::Tool(_) => "tool",
            Body::Group { .. } => "group",
            Body::Subagent { .. } => "subagent",
            Body::Agent { .. } => "agent",
            Body::Plan(_) => "plan",
            Body::Permission(_) => "permission",
            Body::Error { .. } => "error",
            Body::Compact { .. } => "compact",
            Body::Divider { .. } => "divider",
            Body::Sent(_) => "sent",
            Body::Started { .. } => "started",
            Body::NativeContinuation { .. } => "nativeContinuation",
            Body::Exit { .. } => "exit",
            Body::Interrupted => "interrupted",
        }
    }

    /// A tool, group or subagent still working, in a turn or in the background.
    pub fn running(&self) -> Option<bool> {
        match &self.body {
            Body::Tool(t) => Some(t.status == Status::Running),
            Body::Sent(sent) => Some(sent.delivery.running()),
            Body::Group { running, .. } | Body::Subagent { running, .. } => Some(*running),
            _ => None,
        }
    }

    /// The sign-in card shows on this row.
    pub fn auth_prompt(&self) -> bool {
        matches!(
            self.body,
            Body::Assistant {
                auth_prompt: true,
                ..
            } | Body::Exit {
                auth_prompt: true,
                ..
            }
        )
    }

    /// One line of what the row says, for the drive bridge's `state`.
    pub fn summary(&self) -> String {
        match &self.body {
            Body::User(u) => {
                let mut s = u.prompt.clone().unwrap_or_else(|| u.text.clone());
                if !u.attachments.is_empty() {
                    s.push_str(&format!(" [{} attached]", u.attachments.len()));
                }
                if let Some(device) = &u.from {
                    s.push_str(&format!(" · from {device}"));
                }
                s
            }
            Body::GoalIteration { .. } => "Goal iteration".into(),
            Body::Assistant { text, .. } | Body::Thinking { text } => text.clone(),
            Body::Skill { name, .. } => name.clone(),
            Body::Tool(t) => tool_summary(t),
            Body::Group { label, members, .. } => format!("{label} ({} rows)", members.len()),
            Body::Subagent { tool, tools, .. } => format!("{} · {tools} tools", tool_summary(tool)),
            Body::Agent { left, .. } => left.text(),
            Body::Plan(p) => p.title.clone(),
            Body::Permission(p) => format!("{} {} · {:?}", p.label, p.summary, p.ask),
            Body::Error { detail, .. } => detail.clone(),
            Body::Compact { label, .. } | Body::Divider { label } => label.clone(),
            Body::Sent(sent) => [
                Some(sent.label.as_str()),
                sent.delivery.words(),
                sent.delivery.why(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · "),
            Body::Started { label, detail, .. } => std::iter::once(label.as_str())
                .chain(detail.as_deref())
                .collect::<Vec<_>>()
                .join(" · "),
            Body::NativeContinuation { lead, reason } => format!("{lead} {reason}"),
            Body::Exit { label, .. } => label.clone(),
            Body::Interrupted => "Turn interrupted".into(),
        }
    }
}

fn tool_summary(t: &Tool) -> String {
    let mut s = t.label.clone();
    if let Some(file) = &t.file {
        s.push_str(&format!(" {}", tools::base_name(file)));
    }
    if !t.args.is_empty() {
        s.push_str(&format!("({})", t.args));
    }
    if let Some(line) = &t.line {
        s.push_str(&format!(" ⎿ {}", line.text));
    }
    s
}

fn parent_id(item: &TranscriptItem) -> Option<&str> {
    match &item.kind {
        ItemKind::Tool { parent_id, .. }
        | ItemKind::Assistant { parent_id, .. }
        | ItemKind::Thinking { parent_id, .. }
        | ItemKind::Skill { parent_id, .. } => parent_id.as_deref(),
        _ => None,
    }
}

pub fn is_top_level(item: &TranscriptItem) -> bool {
    parent_id(item).is_none()
}

/// The top-level item a tool call sits under: itself, or the Task a subagent's call ran in.
pub fn top_level_of<'a>(items: &'a [TranscriptItem], tool: &str) -> Option<&'a TranscriptItem> {
    let by_tool = |id: &str| {
        items
            .iter()
            .find(|it| matches!(&it.kind, ItemKind::Tool { tool_use_id, .. } if tool_use_id == id))
    };
    std::iter::successors(by_tool(tool), |it| parent_id(it).and_then(by_tool))
        .take(items.len())
        .last()
        .filter(|it| is_top_level(it))
}

/// `tailStart`: the first top-level item shown stays put; else the newest `TAIL_ITEMS`.
pub fn tail_start(top: &[&TranscriptItem], first: Option<&str>) -> usize {
    first
        .and_then(|id| top.iter().position(|it| it.id == id))
        .unwrap_or(top.len().saturating_sub(TAIL_ITEMS))
}

/// The rows a list mounts from `first` through `last`; returns them with where the window starts
/// and ends among the top-level items, and how many there are.
#[derive(Default)]
pub struct Built {
    pub rows: Vec<Row>,
    pub start: usize,
    /// One past the last top-level item mounted: short of `top_level` while newer ones are held.
    pub end: usize,
    pub top_level: usize,
    /// The top-level item the window starts at, which stays put as items arrive.
    pub first: Option<String>,
    /// The last top-level item mounted.
    pub last: Option<String>,
    /// The user turns past `end`.
    pub hidden_turns: usize,
    /// Where a page further down would end; `None` when that reaches the newest.
    pub next_page: Option<String>,
    pub first_agent_message_id: Option<String>,
}

fn first_agent_message_id(top: &[&TranscriptItem], start: usize) -> Option<String> {
    for (idx, item) in top.iter().enumerate() {
        match &item.kind {
            ItemKind::Rewound | ItemKind::Compact { .. } | ItemKind::Received { .. } => {
                return None;
            }
            ItemKind::User {
                text,
                prompt_name,
                author,
                ..
            } => {
                if idx < start {
                    return None;
                }
                if author.as_ref().is_some_and(ClientRef::is_agent) {
                    return None;
                }
                if prompt_name.is_none() && parse_incoming(text).is_some() {
                    return None;
                }
                if prompt_name
                    .as_deref()
                    .is_some_and(hyprlayer_core::pipeline::is_system_prompt)
                {
                    return None;
                }
                return Some(item.id.clone());
            }
            _ => {}
        }
    }
    None
}

impl Built {
    pub fn hidden(&self) -> bool {
        self.end < self.top_level
    }
}

pub fn build(items: &[TranscriptItem], first: Option<&str>, last: Option<&str>, ctx: Ctx) -> Built {
    let mut children: HashMap<&str, Vec<&TranscriptItem>> = HashMap::new();
    for item in items {
        // An empty parent id is neither top level nor anyone's child, as in TS.
        if let Some(parent) = parent_id(item).filter(|p| !p.is_empty()) {
            children.entry(parent).or_default().push(item);
        }
    }
    let top: Vec<&TranscriptItem> = items.iter().filter(|it| is_top_level(it)).collect();
    let start = tail_start(&top, first);
    // A held end that is gone (a rewind, a reload) holds nothing back, as a lost `first` does.
    let end = last
        .and_then(|id| top.iter().position(|it| it.id == id))
        .map_or(top.len(), |at| (at + 1).max(start));
    let introduced = LazyCell::new(|| introductions(items));
    let titles = |id: &str| {
        (ctx.naming.titles)
            .and_then(|title| title(id))
            .or_else(|| introduced.get(id).cloned())
    };
    let naming = Naming {
        titles: Some(&titles),
        ..ctx.naming
    };
    let fold = Fold {
        items,
        children: &children,
        plans: plan_revisions(items),
        background: background::tasks(items)
            .into_iter()
            .map(|t| t.tool_use_id)
            .collect(),
        asking: items
            .iter()
            .filter_map(|it| match &it.kind {
                ItemKind::Permission {
                    tool_use_id: Some(id),
                    decision: None,
                    ..
                } => Some(id.clone()),
                _ => None,
            })
            .collect(),
        unmatched_ask: items.iter().any(|it| {
            matches!(
                it.kind,
                ItemKind::Permission {
                    tool_use_id: None,
                    decision: None,
                    ..
                }
            )
        }),
        held: held_sends(items),
        ctx: Ctx { naming, ..ctx },
    };
    let pending = (fold.ctx.compacting && end == top.len()).then(|| Row {
        id: "compacting".into(),
        body: Body::Divider {
            label: "Compacting…".into(),
        },
    });
    Built {
        rows: (fold
            .list(&top[start..end], false, end == top.len())
            .into_iter())
        .chain(pending)
        .collect(),
        start,
        end,
        top_level: top.len(),
        first: top.get(start).map(|it| it.id.clone()),
        last: end
            .checked_sub(1)
            .and_then(|at| top.get(at))
            .map(|it| it.id.clone()),
        hidden_turns: (top[end..].iter())
            .filter(|it| matches!(it.kind, ItemKind::User { .. }))
            .count(),
        next_page: top.get(end + EARLIER_ITEMS - 1).map(|it| it.id.clone()),
        first_agent_message_id: first_agent_message_id(&top, start),
    }
}

/// Where the "new from another device" line goes: before the first row holding an item at
/// `seq` or later.
pub fn divider_at(rows: &[Row], items: &[TranscriptItem], seq: i64) -> Option<usize> {
    let fresh: HashSet<&str> = items
        .iter()
        .filter(|it| it.seq.is_some_and(|s| s >= seq))
        .map(|it| it.id.as_str())
        .collect();
    rows.iter().position(|row| {
        mounted_ids(std::slice::from_ref(row))
            .iter()
            .any(|id| fresh.contains(id.as_str()))
    })
}

enum Unit<'a> {
    Single(&'a TranscriptItem),
    Group {
        items: Vec<&'a TranscriptItem>,
        explored: Option<Vec<ActionCount>>,
    },
}

struct Fold<'a> {
    items: &'a [TranscriptItem],
    children: &'a HashMap<&'a str, Vec<&'a TranscriptItem>>,
    plans: HashMap<String, Plan>,
    /// `OpenBackgroundIds`: a spawn's launch ack says nothing about whether its work still runs.
    background: HashSet<String>,
    asking: HashSet<String>,
    unmatched_ask: bool,
    held: HashSet<String>,
    ctx: Ctx<'a>,
}

fn introductions(items: &[TranscriptItem]) -> HashMap<&str, String> {
    let senders = items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Received {
                from,
                agent_id,
                address,
                ..
            } => Some((agent_id.as_deref(), address.as_deref(), from.as_str())),
            ItemKind::User {
                text,
                prompt_name: None,
                ..
            } => [text.lines().next(), text.lines().next_back()]
                .into_iter()
                .flatten()
                .filter(|line| {
                    line.starts_with("[from agent ")
                        || line.starts_with("[from another project's Lead ")
                })
                .find_map(|line| AGENT.captures(line).or_else(|| OTHER_LEAD.captures(line)))
                .and_then(|header| {
                    let id = header.get(2)?.as_str();
                    Some((Some(id), None, header.get(1)?.as_str()))
                }),
            _ => None,
        })
        .flat_map(|(id, address, name)| {
            [id, address]
                .into_iter()
                .flatten()
                .map(|key| (key, name.to_string()))
        });
    let subagents = items.iter().filter_map(|it| match &it.kind {
        ItemKind::Tool {
            name,
            input,
            result: Some(result),
            ..
        } if matches!(name.as_str(), "Agent" | "Task") => {
            let (_, id) = result.content.rsplit_once("agentId: ")?;
            Some((id.split_whitespace().next()?, subagents::title(input)))
        }
        _ => None,
    });
    senders.chain(subagents).collect()
}

fn receipt(item: &TranscriptItem) -> Option<LeadMessageReceipt> {
    match &item.kind {
        ItemKind::Tool {
            name,
            result: Some(result),
            ..
        } if tools::is_letter(name) => serde_json::from_str(&answer_text(&result.content)).ok(),
        _ => None,
    }
}

pub fn letter_threads(items: &[TranscriptItem]) -> HashSet<String> {
    (items.iter())
        .filter_map(receipt)
        .map(|receipt| receipt.thread_id)
        .collect()
}

fn held_sends(items: &[TranscriptItem]) -> HashSet<String> {
    items
        .iter()
        .enumerate()
        .filter_map(|(at, it)| match &it.kind {
            ItemKind::MessageHeld { to } => Some((at, to)),
            _ => None,
        })
        .filter_map(|(at, to)| {
            items[..at].iter().rev().find_map(|it| match &it.kind {
                ItemKind::Tool {
                    tool_use_id,
                    name,
                    input,
                    ..
                } => tools::sent_message(name, input)
                    .filter(|sent| sent.to.trim_start_matches('@') == to)
                    .map(|_| tool_use_id.clone()),
                _ => None,
            })
        })
        .collect()
}

fn tool_use_id(item: &TranscriptItem) -> Option<&str> {
    match &item.kind {
        ItemKind::Tool { tool_use_id, .. } => Some(tool_use_id),
        _ => None,
    }
}

fn is_quiet(item: &TranscriptItem) -> bool {
    matches!(item.kind, ItemKind::Tool { .. } | ItemKind::Thinking { .. })
}

/// File tools and skill chips stay visible rather than folding into a tool group.
fn is_standalone(item: &TranscriptItem) -> bool {
    match &item.kind {
        ItemKind::Tool { name, input, .. } => {
            name == "Skill" || tools::file_path(name, input).is_some()
        }
        _ => false,
    }
}

fn visible(item: &TranscriptItem) -> bool {
    match &item.kind {
        ItemKind::Permission { decision, .. } => !matches!(
            decision,
            Some(PermissionDecision::Allow | PermissionDecision::Withdrawn)
        ),
        ItemKind::Tool { name, result, .. } => {
            !tools::is_hidden(name, result.as_ref().is_some_and(|r| r.is_error))
        }
        ItemKind::Relaunched { quiet, .. } => !quiet,
        ItemKind::TaskUpdate { opened_turn, .. } => *opened_turn,
        ItemKind::MessageHeld { .. } => false,
        _ => true,
    }
}

impl<'a> Fold<'a> {
    fn asks(&self, tool_use_id: &str, answered: bool) -> bool {
        self.asking.contains(tool_use_id) || (self.unmatched_ask && !answered)
    }

    fn keep_out(&self, item: &TranscriptItem) -> bool {
        matches!(&item.kind, ItemKind::Tool { name, .. } if tools::sent_message(name, "").is_some())
            || tool_use_id(item).is_some_and(|id| {
                self.children.contains_key(id)
                    || self.plans.contains_key(id)
                    || self.agent(id).is_some()
            })
    }

    fn agent(&self, tool: &str) -> Option<&Option<Left>> {
        self.ctx.agents.and_then(|lines| lines.get(tool))
    }

    /// A running subagent lives in the drawer alone.
    fn in_drawer(&self, item: &TranscriptItem) -> bool {
        tool_use_id(item).is_some_and(|id| matches!(self.agent(id), Some(None)))
    }

    /// `ItemList`: a subagent's runs fold whole; the main list folds only read/search runs.
    fn list(&self, items: &[&'a TranscriptItem], fold_tools: bool, tail: bool) -> Vec<Row> {
        let mut shown: Vec<&TranscriptItem> = Vec::with_capacity(items.len());
        for &item in items.iter().filter(|it| visible(it) && !self.in_drawer(it)) {
            let failed_start = matches!(
                item.kind,
                ItemKind::Exit {
                    outcome: ExitOutcome::SpawnFailed,
                    ..
                }
            );
            let follows_failed_start = shown.last().is_some_and(|prev| {
                matches!(
                    prev.kind,
                    ItemKind::Exit {
                        outcome: ExitOutcome::SpawnFailed,
                        ..
                    }
                )
            });
            if failed_start && follows_failed_start {
                if let Some(last) = shown.last_mut() {
                    *last = item;
                }
            } else {
                shown.push(item);
            }
        }
        let units = if fold_tools {
            self.units(&shown)
        } else {
            self.explored_units(&shown)
        };
        let last = units
            .iter()
            .rposition(
                |u| !matches!(u, Unit::Single(it) if matches!(it.kind, ItemKind::Thinking { .. })),
            )
            .unwrap_or(0);
        units
            .into_iter()
            .enumerate()
            .filter_map(|(at, u)| self.row(u, tail && at == last))
            .collect()
    }

    fn units(&self, items: &[&'a TranscriptItem]) -> Vec<Unit<'a>> {
        let mut units = Vec::new();
        let mut run: Vec<&TranscriptItem> = Vec::new();
        let flush = |run: &mut Vec<&'a TranscriptItem>, units: &mut Vec<Unit<'a>>| match run.len() {
            0 => {}
            1 => units.push(Unit::Single(run.remove(0))),
            _ => units.push(Unit::Group {
                items: std::mem::take(run),
                explored: None,
            }),
        };
        for &item in items {
            if is_quiet(item) && !self.keep_out(item) && !is_standalone(item) {
                run.push(item);
            } else {
                flush(&mut run, &mut units);
                units.push(Unit::Single(item));
            }
        }
        flush(&mut run, &mut units);
        units
    }

    fn explored_units(&self, items: &[&'a TranscriptItem]) -> Vec<Unit<'a>> {
        let mut units = Vec::new();
        let mut run: Vec<&TranscriptItem> = Vec::new();
        let mut kinds: Vec<ActionCount> = Vec::new();
        let flush = |run: &mut Vec<&'a TranscriptItem>,
                     kinds: &mut Vec<ActionCount>,
                     units: &mut Vec<Unit<'a>>| {
            let end = run
                .iter()
                .rposition(|it| matches!(it.kind, ItemKind::Tool { .. }))
                .map_or(0, |i| i + 1);
            let tail = run.split_off(end);
            if !kinds.is_empty() {
                units.push(Unit::Group {
                    items: std::mem::take(run),
                    explored: Some(std::mem::take(kinds)),
                });
            } else {
                units.extend(run.drain(..).map(Unit::Single));
            }
            units.extend(tail.into_iter().map(Unit::Single));
            run.clear();
            kinds.clear();
        };
        for &item in items {
            let kind = match &item.kind {
                ItemKind::Tool { name, input, .. }
                    if !self.keep_out(item)
                        && !tools::is_ask(name)
                        && !tools::is_edit(name)
                        && name != "Skill" =>
                {
                    Some(tools::run_kind(name, input, self.ctx.naming))
                }
                _ => None,
            };
            if let Some(kind) = kind {
                run.push(item);
                tally(&mut kinds, kind);
            } else if matches!(item.kind, ItemKind::Thinking { .. }) && !run.is_empty() {
                run.push(item);
            } else {
                flush(&mut run, &mut kinds, &mut units);
                units.push(Unit::Single(item));
            }
        }
        flush(&mut run, &mut kinds, &mut units);
        units
    }

    fn row(&self, unit: Unit<'a>, tail: bool) -> Option<Row> {
        match unit {
            Unit::Single(item) => self.single(item),
            Unit::Group { items, explored } => {
                let id = items.first()?.id.clone();
                let calls: Vec<(&Option<ToolResult>, &str)> = items
                    .iter()
                    .filter_map(|it| match &it.kind {
                        ItemKind::Tool {
                            result,
                            tool_use_id,
                            ..
                        } => Some((result, tool_use_id.as_str())),
                        _ => None,
                    })
                    .collect();
                let live = explored.is_some() && tail && self.ctx.busy;
                let running = live
                    || calls.iter().any(|(r, id)| {
                        (self.ctx.busy && r.is_none()) || self.background.contains(*id)
                    });
                let asking = calls.iter().any(|(r, id)| self.asks(id, r.is_some()));
                let failed = calls
                    .iter()
                    .filter(|(r, _)| r.as_ref().is_some_and(|r| r.is_error))
                    .count();
                let label = match &explored {
                    Some(kinds) => tools::explore_label(kinds, running || asking, self.ctx.naming),
                    None if !calls.is_empty() => format!(
                        "{} tool call{}",
                        calls.len(),
                        if calls.len() == 1 { "" } else { "s" }
                    ),
                    None => format!("{} steps", items.len()),
                };
                let members = items.iter().filter_map(|it| self.member(it)).collect();
                Some(Row {
                    id,
                    body: Body::Group {
                        label,
                        explored: explored.is_some(),
                        running,
                        failed,
                        asking,
                        members,
                    },
                })
            }
        }
    }

    fn member(&self, item: &TranscriptItem) -> Option<Row> {
        let body = match &item.kind {
            ItemKind::Tool { .. } => Body::Tool(self.tool(item)?),
            ItemKind::Thinking { text, .. } => Body::Thinking { text: text.clone() },
            _ => return None,
        };
        Some(Row {
            id: item.id.clone(),
            body,
        })
    }

    fn tool(&self, item: &TranscriptItem) -> Option<Tool> {
        let ItemKind::Tool {
            tool_use_id,
            name,
            input,
            result,
            skill_body,
            ..
        } = &item.kind
        else {
            return None;
        };
        let naming = self.ctx.naming;
        let file = tools::file_path(name, input);
        let subagent = tools::subagent_type(name, input);
        let summary = if file.is_some() {
            String::new()
        } else {
            tools::summary(name, input, naming)
        };
        let failed = result.as_ref().is_some_and(|r| r.is_error);
        let quiet_ok = (file.is_some() || name == "Skill") && !failed;
        let status = match result {
            _ if self.background.contains(tool_use_id) => Status::Running,
            Some(r) if r.is_error => Status::Failed,
            Some(_) => Status::Done,
            None if self.ctx.busy => Status::Running,
            None => Status::Pending,
        };
        let has_diff = if name == "Edit" && file.is_some() {
            true
        } else {
            tools::has_edit_diff(name, input)
        };
        Some(Tool {
            tool_use_id: tool_use_id.clone(),
            name: name.clone(),
            label: if subagent.is_empty() {
                tools::display_name(name, naming)
            } else {
                subagent.clone()
            },
            args: if summary != subagent {
                summary
            } else {
                String::new()
            },
            has_diff,
            file,
            status,
            line: result
                .as_ref()
                .filter(|_| !quiet_ok)
                .map(|r| tools::result_line(name, input, &r.content, r.is_error)),
            input: if input.is_empty() || input == "{}" {
                String::new()
            } else {
                input.clone()
            },
            skill_body: skill_body.clone(),
            result: result.clone().filter(|_| name != "Skill"),
        })
    }

    fn sent(&self, item: &TranscriptItem) -> Option<Sent> {
        let ItemKind::Tool {
            tool_use_id,
            name,
            input,
            result,
            ..
        } = &item.kind
        else {
            return None;
        };
        let message = tools::sent_message(name, input)?;
        let receipt = receipt(item);
        let letter = (receipt.as_ref().zip(self.ctx.letters)).and_then(|(r, letters)| letters(r));
        let delivery = match (
            Delivery::of(&message, result.as_ref(), self.ctx.busy),
            &receipt,
        ) {
            _ if self.asks(tool_use_id, result.is_some()) => Delivery::Asking,
            (_, Some(receipt)) => Delivery::of_letter(
                letter.as_ref().map_or(receipt.state, |letter| letter.state),
                letter.as_ref().and_then(|letter| letter.reason.as_deref()),
            ),
            (Delivery::Sent, None) if self.held.contains(tool_use_id) => Delivery::Held,
            (delivery, None) => delivery,
        };
        let to = letter.map_or(message.to, |letter| letter.to);
        Some(Sent {
            label: tools::message_to(&to, self.ctx.naming),
            result: result
                .clone()
                .filter(|_| message.waits || (receipt.is_none() && delivery.why().is_some()))
                .map(|result| match result.is_error {
                    true => ToolResult {
                        content: tools::plain_refusal(&answer_text(&result.content)).to_string(),
                        ..result
                    },
                    false => result,
                }),
            text: message.text,
            delivery,
        })
    }

    /// `renderSingle`: one row per item kind, and none for the kinds TS draws nothing for.
    fn single(&self, item: &TranscriptItem) -> Option<Row> {
        let body = match &item.kind {
            ItemKind::User {
                text,
                stage,
                attachments,
                prompt_name,
                author,
                client_message_id,
                ..
            } => {
                if prompt_name.as_deref() == Some(GOAL_PROMPT) {
                    Body::GoalIteration {
                        text: text.clone(),
                        client_message_id: client_message_id.clone(),
                    }
                } else {
                    let incoming = prompt_name
                        .is_none()
                        .then(|| parse_incoming(text))
                        .flatten();
                    let from = author
                        .as_ref()
                        .filter(|a| {
                            incoming.is_none()
                                && self.ctx.self_id.is_some_and(|me| a.client_id != me)
                        })
                        .map(|a| a.device.clone());
                    Body::User(User {
                        text: text.clone(),
                        stage: stage.clone().filter(|s| s != "general"),
                        attachments: attachments.clone(),
                        prompt: prompt_name.clone(),
                        from,
                        review: (prompt_name.as_deref() == Some(REVIEW_PROMPT))
                            .then(|| parse_review(text))
                            .flatten(),
                        incoming,
                        can_rewind: true,
                    })
                }
            }
            ItemKind::Received {
                from,
                text,
                agent_id,
                address,
                ..
            } => Body::User(User {
                text: text.clone(),
                stage: None,
                attachments: Vec::new(),
                prompt: None,
                from: None,
                review: None,
                incoming: Some(from_agent(
                    &(address.as_deref())
                        .filter(|address| tools::is_subagent(address))
                        .zip(self.ctx.naming.titles)
                        .and_then(|(address, title)| title(address))
                        .unwrap_or_else(|| from.clone()),
                    text.trim().to_string(),
                    agent_id.as_deref(),
                )),
                can_rewind: false,
            }),
            ItemKind::Assistant {
                text, streaming, ..
            } => Body::Assistant {
                text: text.clone(),
                streaming: *streaming,
                auth_prompt: self.ctx.auth_open == Some(item.id.as_str()),
            },
            ItemKind::Thinking { text, .. } => Body::Thinking { text: text.clone() },
            ItemKind::Skill { name, body, .. } => Body::Skill {
                name: name.clone(),
                body: Some(body.clone()),
                tool: false,
            },
            ItemKind::Tool {
                tool_use_id,
                name,
                input,
                result,
                skill_body,
                ..
            } => {
                if let Some(Some(left)) = self.agent(tool_use_id) {
                    // A backgrounded call's result is only its launch ack.
                    let ack = background::is_spawn(name, input);
                    let tool = self.tool(item)?;
                    Body::Agent {
                        left: left.clone(),
                        tool: Tool {
                            result: result
                                .clone()
                                .filter(|r| r.is_error || !ack)
                                .and(tool.result),
                            ..tool
                        },
                        children: self
                            .children
                            .get(tool_use_id.as_str())
                            .map_or_else(Vec::new, |kids| self.list(kids, true, false)),
                    }
                } else if let Some(kids) = self.children.get(tool_use_id.as_str()) {
                    let tool = self.tool(item)?;
                    let running = self.background.contains(tool_use_id)
                        || (self.ctx.busy && result.is_none());
                    Body::Subagent {
                        tools: kids
                            .iter()
                            .filter(|k| matches!(k.kind, ItemKind::Tool { .. }))
                            .count(),
                        running,
                        children: self.list(kids, true, false),
                        tool,
                    }
                } else if let Some(plan) = self.plans.get(tool_use_id) {
                    Body::Plan(plan.clone())
                } else if let Some(skill) = (name == "Skill"
                    && !result.as_ref().is_some_and(|r| r.is_error))
                .then(|| skill_name(input))
                .flatten()
                {
                    Body::Skill {
                        name: skill,
                        body: skill_body.clone(),
                        tool: true,
                    }
                } else if let Some(sent) = self.sent(item) {
                    Body::Sent(sent)
                } else {
                    Body::Tool(self.tool(item)?)
                }
            }
            ItemKind::Permission {
                request_id,
                tool_name,
                input,
                decision,
                always_ask,
                ..
            } => Body::Permission(Permission {
                request_id: request_id.clone(),
                tool_name: tool_name.clone(),
                label: tools::call_label(tool_name, input, self.ctx.naming),
                summary: tools::summary(tool_name, input, self.ctx.naming),
                file: tools::file_path(tool_name, input),
                ask: match decision {
                    None => Ask::Open,
                    Some(PermissionDecision::Expired) => Ask::Expired,
                    Some(_) => Ask::Denied,
                },
                always_ask: *always_ask,
            }),
            ItemKind::Error { detail, raw } => Body::Error {
                detail: detail.clone(),
                raw: raw.clone(),
            },
            ItemKind::Compact {
                trigger,
                pre_tokens,
                summary,
            } => {
                let label = if trigger == "manual" {
                    "Conversation compacted"
                } else {
                    "Context compacted"
                };
                let tokens =
                    pre_tokens.map_or(String::new(), |n| format!(" · {} before", format_tokens(n)));
                Body::Compact {
                    label: format!("{label}{tokens}"),
                    summary: summary.clone(),
                }
            }
            ItemKind::Wakeup { reason } => Body::Started {
                by: StartedBy::Wakeup,
                label: "Scheduled wakeup".into(),
                detail: reason.clone(),
            },
            ItemKind::TaskUpdate {
                tool_use_id,
                status,
                ..
            } => Body::Started {
                by: StartedBy::Task,
                label: match status.as_str() {
                    "completed" => "Background task finished".into(),
                    "failed" => "Background task failed".into(),
                    "stopped" | "killed" => "Background task stopped".into(),
                    _ => return None,
                },
                detail: (tool_use_id.as_deref()).and_then(|id| background::label(self.items, id)),
            },
            ItemKind::MessageHeld { .. } => return None,
            ItemKind::NativeContinuation { reason, native } => Body::NativeContinuation {
                lead: match native {
                    hyprlayer_client::session::NativeKind::Goal => "Native /goal not met:".into(),
                    hyprlayer_client::session::NativeKind::Hook => {
                        "Stop hook continued the turn:".into()
                    }
                },
                reason: reason.clone(),
            },
            ItemKind::Relaunched { .. } => Body::Divider {
                label: "Agent relaunched".into(),
            },
            ItemKind::Rewound => Body::Divider {
                label: "Rewound to here".into(),
            },
            ItemKind::Exit {
                outcome: ExitOutcome::Killed | ExitOutcome::Detached,
                ..
            } if self.ctx.replaced => return None,
            ItemKind::Exit {
                outcome,
                code,
                stderr_tail,
            } => {
                let bad = matches!(outcome, ExitOutcome::Crashed | ExitOutcome::SpawnFailed);
                let remedy = (bad && is_auth_exit(stderr_tail))
                    .then(|| format!("{} isn't signed in.", self.ctx.harness_label));
                let code = code
                    .filter(|c| *c != 0)
                    .map_or(String::new(), |c| format!(" (exit {c})"));
                Body::Exit {
                    label: format!("{}{code}", exit_label(*outcome)),
                    bad,
                    stderr: (bad && remedy.is_none() && !stderr_tail.is_empty())
                        .then(|| stderr_tail.clone()),
                    auth_prompt: self.ctx.auth_open == Some(item.id.as_str()),
                    cut_off: stderr_tail.starts_with(CUT_OFF_START),
                    remedy,
                }
            }
            ItemKind::Interrupted { cut_by } if cut_by.is_some_and(CutBy::is_noticed) => {
                Body::Interrupted
            }
            ItemKind::Interrupted { .. } => return None,
        };
        Some(Row {
            id: item.id.clone(),
            body,
        })
    }
}

fn skill_name(input: &str) -> Option<String> {
    match tools::parse_input(input)?.get("skill")? {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

pub fn exit_label(outcome: ExitOutcome) -> &'static str {
    match outcome {
        ExitOutcome::Completed => "Session completed",
        ExitOutcome::Interrupted => "Turn interrupted",
        ExitOutcome::Crashed => "Session crashed",
        ExitOutcome::Killed | ExitOutcome::Detached => "Session ended",
        ExitOutcome::SpawnFailed => "Failed to start session",
    }
}

const CUT_OFF_START: &str = "The server stopped before the agent reported";

pub fn is_auth_exit(stderr: &str) -> bool {
    static AUTH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)/login\b|not logged in|unauthor").expect("a valid pattern")
    });
    AUTH.is_match(stderr)
}

pub use crate::format::format_tokens;

fn string_field(input: &str, key: &str) -> Option<String> {
    match tools::parse_input(input)?.get(key)? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// A Write or Edit to a plans path that succeeded (`docFromTool` without the docs index).
fn written_plan(item: &TranscriptItem) -> Option<String> {
    let ItemKind::Tool {
        name,
        input,
        result: Some(result),
        ..
    } = &item.kind
    else {
        return None;
    };
    if result.is_error || !["Write", "Edit", "MultiEdit"].contains(&name.as_str()) {
        return None;
    }
    string_field(input, "file_path").filter(|p| tools::is_plan_path(p))
}

fn plan_title(key: &str, text: Option<&str>) -> String {
    let heading = text.and_then(|t| {
        t.lines()
            .find_map(|l| l.strip_prefix("# ").map(|h| h.trim().to_string()))
    });
    heading.unwrap_or_else(|| {
        if key == INLINE_PLAN_KEY {
            "Plan".into()
        } else {
            tools::doc_title(key)
        }
    })
}

/// The newest plan presented or written, as `planKeyForSession` picks it.
pub fn newest_plan(items: &[TranscriptItem]) -> Option<Plan> {
    let mut plans = plan_revisions(items);
    let newest = items.iter().rev().find_map(|it| match &it.kind {
        ItemKind::Tool { tool_use_id, .. } if plans.contains_key(tool_use_id) => {
            Some(tool_use_id.clone())
        }
        _ => None,
    })?;
    plans.remove(&newest)
}

/// `planRevisions`: the last finished write or presentation of each plan in a user turn, by
/// tool use id.
fn plan_revisions(items: &[TranscriptItem]) -> HashMap<String, Plan> {
    let mut ordered: Vec<(String, String)> = Vec::new();
    let mut turn: HashMap<String, usize> = HashMap::new();
    let mut inline_text: Option<String> = None;
    let mut last_written: Option<String> = None;
    for item in items {
        if matches!(item.kind, ItemKind::User { .. }) {
            turn.clear();
            continue;
        }
        let ItemKind::Tool {
            tool_use_id,
            name,
            input,
            parent_id: None,
            ..
        } = &item.kind
        else {
            continue;
        };
        let key = if ["ExitPlanMode", "ProposedPlan", "plan_exit"].contains(&name.as_str()) {
            let text = string_field(input, "plan");
            let file = string_field(input, "planFilePath");
            let key = file.or_else(|| {
                (name != "ProposedPlan")
                    .then(|| last_written.clone())
                    .flatten()
            });
            if key.is_none() && text.is_none() {
                continue;
            }
            let key = key.unwrap_or_else(|| INLINE_PLAN_KEY.into());
            if key == INLINE_PLAN_KEY {
                inline_text = text;
            }
            key
        } else {
            match written_plan(item) {
                Some(path) => {
                    last_written = Some(path.clone());
                    path
                }
                None => continue,
            }
        };
        let entry = (tool_use_id.clone(), key.clone());
        match turn.get(&key) {
            Some(&at) => ordered[at] = entry,
            None => {
                turn.insert(key, ordered.len());
                ordered.push(entry);
            }
        }
    }
    let latest: HashMap<&str, &str> = ordered
        .iter()
        .map(|(id, key)| (key.as_str(), id.as_str()))
        .collect();
    ordered
        .iter()
        .map(|(id, key)| {
            let text = (key == INLINE_PLAN_KEY)
                .then(|| inline_text.clone())
                .flatten();
            let plan = Plan {
                tool_use_id: id.clone(),
                key: key.clone(),
                title: plan_title(key, text.as_deref()),
                superseded: latest.get(key.as_str()) != Some(&id.as_str()),
                text,
            };
            (id.clone(), plan)
        })
        .collect()
}

static REVIEW_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^Review · Changes requested · (\d+) / (\d+) viewed · (\d+) (comments?)$")
        .expect("a valid pattern")
});
static REVIEW_ITEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^- `([^`]+):(\d+)( \(removed line\))?` (.+)$").expect("a valid pattern")
});
const REVIEW_FOOTER: &str =
    "Address each comment, then stop. Files you change go back to unviewed in the review.";

/// `parseReviewMessage`, without the note replies' split; `None` shows the plain prompt card.
fn parse_review(text: &str) -> Option<Review> {
    let lines: Vec<&str> = text.split('\n').collect();
    let head = REVIEW_HEADER.captures(lines.first()?)?;
    if lines.get(1) != Some(&"") || lines.last() != Some(&REVIEW_FOOTER) {
        return None;
    }
    let number = |i: usize| head.get(i)?.as_str().parse::<u32>().ok();
    let count = number(3)?;
    if (count == 1) != (&head[4] == "comment") {
        return None;
    }
    let mut items = Vec::new();
    let mut start = lines.len() - 1;
    if count > 0 {
        if lines.get(lines.len().checked_sub(2)?) != Some(&"") {
            return None;
        }
        let mut continuation: Vec<&str> = Vec::new();
        let mut i = lines.len().checked_sub(3)?;
        while i >= 2 && items.len() < count as usize {
            let line = lines[i];
            if let Some(m) = REVIEW_ITEM.captures(line) {
                let body = std::iter::once(&m[4])
                    .chain(continuation.drain(..).rev())
                    .collect::<Vec<_>>()
                    .join("\n");
                items.push(ReviewItem {
                    path: m[1].to_string(),
                    line: m[2].parse().ok()?,
                    body,
                });
            } else {
                continuation.push(line.strip_prefix("  ")?);
            }
            i -= 1;
        }
        items.reverse();
        if items.len() < count as usize || !continuation.is_empty() {
            return None;
        }
        start = i + 1;
    }
    let summary = if start > 2 {
        if !lines[start - 1].is_empty() || start - 1 <= 2 {
            return None;
        }
        Some(lines[2..start - 1].join("\n"))
    } else {
        None
    };
    Some(Review {
        viewed: number(1)?,
        files: number(2)?,
        count,
        summary,
        items,
    })
}

static WAKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[from hyprlayer · wake ([^\]\s]+)\]$").expect("a valid pattern")
});
static AGENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\[from agent "(.*)" · ([^\]\s]+)\]$"#).expect("a valid pattern")
});
static OTHER_LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\[from another project's Lead "(.*)" · ([^\]\s]+)\]$"#).expect("a valid pattern")
});
static AGENT_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b(session|terminal) ([0-9a-f][0-9a-f-]{7,})(?: "((?:[^"\\]|\\.)*)")?"#)
        .expect("a valid pattern")
});
static PR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?) — (https?://\S+)$").expect("a valid pattern"));
static PR_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^PR #\d+").expect("a valid pattern"));

/// `wakeReport`: the summary's agent refs become their titles and links, a trailing PR url a link.
fn wake_report(report: &str, wake: &str) -> Incoming {
    let (line, more) = report.split_once('\n').unwrap_or((report, ""));
    let refs: Vec<(String, String)> = AGENT_REF
        .captures_iter(line)
        .map(|c| (c[1].to_string(), c[2].to_string()))
        .collect();
    let summary = AGENT_REF
        .replace_all(line, |c: &regex::Captures| {
            c.get(3)
                .map_or(c[1].to_string(), |t| t.as_str().to_string())
        })
        .into_owned();
    let pr = PR
        .captures(&summary)
        .map(|c| (c[1].to_string(), c[2].to_string()));
    let summary = pr.as_ref().map_or(summary.clone(), |(s, _)| s.clone());
    let links = refs
        .iter()
        .map(|(kind, id)| IncomingLink::Agent {
            label: if kind == "session" {
                "Open session".into()
            } else {
                "Open terminal".into()
            },
            id: id.clone(),
        })
        .chain(pr.map(|(_, url)| {
            IncomingLink::Pr {
                label: PR_NUMBER
                    .find(&summary)
                    .map_or("Open PR".into(), |m| m.as_str().to_string()),
                url,
            }
        }))
        .collect();
    Incoming {
        kind: IncomingKind::Wake,
        title: format!("Wake · {summary}"),
        body: more.trim().to_string(),
        ids: std::iter::once(format!("wake {wake}"))
            .chain(refs.iter().map(|(kind, id)| format!("{kind} {id}")))
            .collect(),
        links,
    }
}

fn without_lead_note(body: &str) -> &str {
    (body.rfind(hyprlayer_core::pipeline::LEAD_NOTE)).map_or(body, |at| body[..at].trim_end())
}

/// A spawned agent's prompt less the server's closing note on how to reach its spawner, which
/// the header's name and Open agent link already show the person.
fn without_spawner_note(body: &str) -> String {
    let note = format!(
        "\n\n{}",
        hyprlayer_core::runtime::agent_control::spawn::SPAWNER_NOTE
    );
    body.rfind(&note)
        .map_or(body, |at| &body[..at])
        .trim_end()
        .to_string()
}

fn from_agent(name: &str, body: String, id: Option<&str>) -> Incoming {
    Incoming {
        kind: IncomingKind::Agent,
        title: format!("Message from {name}"),
        body,
        ids: id.map(str::to_string).into_iter().collect(),
        links: id
            .map(|id| IncomingLink::Agent {
                label: "Open agent".into(),
                id: id.to_string(),
            })
            .into_iter()
            .collect(),
    }
}

/// `parseIncomingMessage`.
fn parse_incoming(text: &str) -> Option<Incoming> {
    if !text.contains("[from ") {
        return None;
    }
    let text = text.trim();
    let first = text.find('\n');
    let head = first.map_or(text, |i| &text[..i]);
    let (header, rest, trailing) = if head.starts_with("[from ") {
        (head, first.map_or("", |i| &text[i + 1..]), false)
    } else {
        match text.rfind('\n') {
            Some(i) => (&text[i + 1..], &text[..i], true),
            None => (text, "", true),
        }
    };
    let body = without_lead_note(rest.trim()).to_string();
    if !trailing {
        if let Some(wake) = WAKE.captures(header) {
            return Some(wake_report(&body, &wake[1]));
        }
        if header == "[from hyprlayer]" {
            return Some(Incoming {
                kind: IncomingKind::Hyprlayer,
                title: "Hyprlayer".into(),
                body,
                ids: Vec::new(),
                links: Vec::new(),
            });
        }
    }
    if let Some(lead) = OTHER_LEAD.captures(header) {
        return Some(Incoming {
            kind: IncomingKind::Agent,
            title: format!("Message from Lead Engineer, {}", &lead[1]),
            body: without_spawner_note(&body),
            ids: vec![lead[2].to_string()],
            links: Vec::new(),
        });
    }
    let agent = AGENT.captures(header)?;
    Some(from_agent(
        &agent[1],
        without_spawner_note(&body),
        Some(&agent[2]),
    ))
}

/// The item ids a list of rows mounts, nested rows included: what the markdown store keeps.
pub fn mounted_ids(rows: &[Row]) -> HashSet<String> {
    fn walk(rows: &[Row], out: &mut HashSet<String>) {
        for row in rows {
            out.insert(row.id.clone());
            match &row.body {
                Body::Group { members, .. } => walk(members, out),
                Body::Subagent { children, .. } | Body::Agent { children, .. } => {
                    walk(children, out)
                }
                _ => {}
            }
        }
    }
    let mut out = HashSet::new();
    walk(rows, &mut out);
    out
}

/// The `tool_use_id`s mounted in `rows`, nested rows included: what the diff cache keeps.
pub fn mounted_tool_use_ids(rows: &[Row]) -> HashSet<String> {
    fn walk(rows: &[Row], out: &mut HashSet<String>) {
        for row in rows {
            match &row.body {
                Body::Tool(tool) => {
                    out.insert(tool.tool_use_id.clone());
                }
                Body::Group { members, .. } => walk(members, out),
                Body::Subagent { tool, children, .. } | Body::Agent { tool, children, .. } => {
                    out.insert(tool.tool_use_id.clone());
                    walk(children, out);
                }
                _ => {}
            }
        }
    }
    let mut out = HashSet::new();
    walk(rows, &mut out);
    out
}

/// `planKeyForSession` for an implement session: the plan its prompt names, else the newest it
/// presented or wrote.
pub fn session_plan(items: &[TranscriptItem], stage: Stage) -> Option<Plan> {
    let newest = newest_plan(items);
    let referenced = referenced_plan(items);
    // `planKeyForSession`: an implement session keeps the plan it was handed; every other stage
    // follows its own newest, so a plan written after one was handed over wins.
    let key = match stage {
        Stage::Implement => referenced.or_else(|| newest.as_ref().map(|p| p.key.clone())),
        _ => newest.as_ref().map(|p| p.key.clone()).or(referenced),
    }?;
    Some(match newest {
        Some(plan) if plan.key == key => plan,
        _ => Plan {
            tool_use_id: String::new(),
            title: tools::doc_title(&key),
            key,
            superseded: false,
            text: None,
        },
    })
}

/// `referencedPlan`: an attached plan, one in the prompt's documents, or `/implement_plan`'s argument.
pub(crate) fn referenced_plan(items: &[TranscriptItem]) -> Option<String> {
    static IMPLEMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^/implement_plan\s+(\S+\.md)").expect("a valid pattern"));
    let (text, attachments) = items.iter().find_map(|it| match &it.kind {
        ItemKind::User {
            text, attachments, ..
        } => Some((text, attachments)),
        _ => None,
    })?;
    if let Some(a) = attachments.iter().find(|a| tools::is_plan_path(&a.path)) {
        return Some(a.path.clone());
    }
    let docs = text.split("\n\nRelevant documents:\n").nth(1).unwrap_or("");
    let listed = docs.lines().find_map(|line| {
        let path = line.trim_prefix("- ").trim();
        tools::is_plan_path(path).then(|| path.to_string())
    });
    listed.or_else(|| {
        IMPLEMENT
            .captures(text)
            .map(|c| c[1].to_string())
            .filter(|p| tools::is_plan_path(p))
    })
}

const EDIT_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];

fn edits_worktree(item: &TranscriptItem, root: &str) -> bool {
    let ItemKind::Tool { name, input, .. } = &item.kind else {
        return false;
    };
    if !EDIT_TOOLS.contains(&name.as_str()) {
        return false;
    }
    let Some(path) = tools::file_path(name, input).map(|p| p.replace('\\', "/")) else {
        return false;
    };
    let bytes = path.as_bytes();
    let absolute = path.starts_with('/')
        || (bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/");
    let rel = match absolute {
        false => Some(path.as_str()),
        true => path.strip_prefix(root).and_then(|p| p.strip_prefix('/')),
    };
    rel.is_some_and(|r| r != "thoughts" && !r.starts_with("thoughts/"))
}

/// `reviewAnchor`: the user item the card sits before, the one opening the turn after the last
/// finished turn that edited the worktree; `None` puts it last.
pub fn anchor<'a>(items: &'a [TranscriptItem], busy: bool, worktree: &str) -> Option<&'a str> {
    let normalized = worktree.replace('\\', "/");
    let root = normalized.trim_end_matches('/');
    let mut starts = Vec::new();
    let mut edited: Vec<bool> = Vec::new();
    for item in items {
        if matches!(item.kind, ItemKind::User { .. }) {
            starts.push(item.id.as_str());
            edited.push(false);
        } else if let Some(last) = edited.last_mut().filter(|e| !**e) {
            *last = edits_worktree(item, root);
        }
    }
    let finished = if busy {
        starts.len().checked_sub(1)?
    } else {
        starts.len()
    };
    match (0..finished).rev().find(|&i| edited[i]) {
        // Nothing seen edited: a running turn still opens below the card.
        None => (busy && finished >= 1).then(|| starts[finished]),
        Some(last) => starts.get(last + 1).copied(),
    }
}
