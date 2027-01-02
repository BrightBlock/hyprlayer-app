use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::time::Instant;

use gpui::{App, Context};
use hyprlayer_client::session::transcript::{ItemKind, ToolResult};
use hyprlayer_core::Harness;
use hyprlayer_models::LeadMessageReceipt;
use hyprlayer_models::agent::Withdraw;
use hyprlayer_proto::WireError;
use hyprlayer_ui::markdown;

use super::super::rows::{self, Body, Built, Plan, Row};
use super::super::store;
use super::super::subagents;
use super::super::sync::SyncPhase;
use super::super::tools::Naming;
use super::render::FRESH;
use super::{Transcript, harness_label};
use crate::format::relative_time;
use crate::plan_doc;
use crate::services::agent_title;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SyncKind {
    Raw,
    Plain,
    KeepBreaks,
    ToolInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SyncStamp {
    kind: SyncKind,
    len: usize,
    hash: u64,
}

impl SyncStamp {
    fn of(kind: SyncKind, source: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        Self {
            kind,
            len: source.len(),
            hash: hasher.finish(),
        }
    }

    fn of_tool(harness: Option<Harness>, name: &str, input: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        harness.map(Harness::as_str).hash(&mut hasher);
        name.hash(&mut hasher);
        input.hash(&mut hasher);
        Self {
            kind: SyncKind::ToolInput,
            len: input.len(),
            hash: hasher.finish(),
        }
    }
}

fn output_text(result: &ToolResult) -> &str {
    if !result.content.is_empty() {
        result.content.as_str()
    } else if result.is_error {
        "(error, no output)"
    } else {
        "(no output)"
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct PlanFacts {
    title: Option<String>,
    phases: usize,
    mtime: Option<f64>,
}

fn open_auth_or_failed_start(entry: &store::SessionEntry) -> Option<&str> {
    store::open_auth_prompt(&entry.view)
        .or_else(|| store::open_failed_start(&entry.view))
        .or_else(|| {
            (entry.link == store::Link::Resuming)
                .then(|| {
                    store::trailing_failed_start(&entry.view)
                        .or_else(|| store::trailing_auth_prompt(&entry.view))
                })
                .flatten()
        })
}

impl Transcript {
    pub fn set_replaced(&mut self, replaced: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.replaced, replaced) != replaced {
            self.rebuild(cx);
        }
    }

    pub(super) fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.follow_letters(cx);
        let model = self.model.read(cx);
        let Some(entry) = model.entry() else {
            self.built = Built::default();
            cx.notify();
            return;
        };
        let lines = self
            .drawer
            .as_ref()
            .map(|spawned| subagents::lines(entry, spawned));
        let sends_now = model.sends_now(cx);
        let titles = |id: &str| agent_title(id, cx);
        let letters = |receipt: &LeadMessageReceipt| self.letters.find(receipt, cx);
        let ctx = rows::Ctx {
            self_id: Some(model.self_id()),
            // `busy={working}`: a pending ask stops the spinners.
            busy: store::is_working(&entry.view),
            naming: Naming {
                harness: entry.harness,
                mcp_servers: &entry.view.mcp_servers,
                cwd: Some(&self.cwd),
                titles: Some(&titles),
            },
            harness_label: harness_label(entry.harness),
            auth_open: open_auth_or_failed_start(entry),
            compacting: entry.view.compacting,
            agents: lines.as_ref(),
            letters: Some(&letters),
            replaced: self.replaced,
        };
        let built = rows::build(
            &entry.view.items,
            self.built.first.as_deref(),
            self.until.as_deref(),
            ctx,
        );
        if self.until != built.last {
            self.until = None;
        }
        self.divider = entry.divider.as_ref().and_then(|d| {
            rows::divider_at(&built.rows, &entry.view.items, d.seq).map(|at| (at, d.device.clone()))
        });
        self.held = entry.sync.as_ref().is_some_and(|s| {
            s.phase != SyncPhase::InSync
                && s.working_device.is_none()
                && (s.remote_rev > s.local_rev || !s.pending_turns.is_empty())
        });
        self.syncing = entry
            .sync
            .as_ref()
            .is_some_and(|s| s.phase == SyncPhase::Syncing);
        self.sent_at = entry
            .view
            .items
            .iter()
            .filter_map(|it| match &it.kind {
                ItemKind::User {
                    created_at: Some(at),
                    ..
                }
                | ItemKind::Received {
                    created_at: Some(at),
                    ..
                } => Some((it.id.clone(), *at)),
                _ => None,
            })
            .collect();
        self.local_rev = entry.sync.as_ref().map_or(0, |s| s.local_rev);
        let divider_seq = entry.divider.as_ref().map(|d| d.seq);
        if divider_seq != self.divider_seq {
            self.divider_seen.set(false);
            self.divider_span.set(None);
            self.fresh_until = divider_seq.map(|_| Instant::now() + FRESH);
        }
        self.divider_seq = divider_seq;
        self.queued = entry.queued.clone();
        self.can_withdraw = match entry.harness.map(Harness::withdraw) {
            Some(Withdraw::Never) => false,
            Some(Withdraw::WithSendNow) => sends_now,
            Some(Withdraw::Always) | None => true,
        };
        let mounted = rows::mounted_ids(&built.rows);
        let queued_len = self.queued.len();
        let keep = |key: &str| {
            let owner = key.split('#').next().unwrap_or(key);
            if owner == "queued" {
                key.strip_prefix("queued#")
                    .and_then(|i| i.parse::<usize>().ok())
                    .is_some_and(|i| i < queued_len)
            } else {
                mounted.contains(owner)
            }
        };
        self.store.retain(keep);
        self.synced.retain(|key, _| keep(key));
        let mounted_tools = rows::mounted_tool_use_ids(&built.rows);
        self.diffs
            .borrow_mut()
            .retain(|id| mounted_tools.contains(id));
        self.images.note_rows(&built.rows);
        self.built = built;
        self.built_at += 1;
        self.rows_rev += 1;
        self.sync_store(cx);
        self.read_plans(cx);
        self.place_ready(cx);
        self.place_goal(cx);
    }

    fn sync_entry(
        &mut self,
        key: &str,
        stamp: SyncStamp,
        build: impl FnOnce() -> Cow<'static, str>,
        cx: &mut App,
    ) {
        if self.synced.get(key) == Some(&stamp) && self.store.get(key).is_some() {
            return;
        }
        let text = build();
        self.store.sync(key, text.as_ref(), cx);
        self.synced.insert(key.to_string(), stamp);
    }

    fn sync_raw(&mut self, key: &str, text: &str, cx: &mut App) {
        let stamp = SyncStamp::of(SyncKind::Raw, text);
        if self.synced.get(key) == Some(&stamp) && self.store.get(key).is_some() {
            return;
        }
        self.store.sync(key, text, cx);
        self.synced.insert(key.to_string(), stamp);
    }

    fn sync_plain(&mut self, key: &str, text: &str, cx: &mut App) {
        let stamp = SyncStamp::of(SyncKind::Plain, text);
        self.sync_entry(key, stamp, || Cow::Owned(markdown::plain(text)), cx);
    }

    fn sync_keep_breaks(&mut self, key: &str, text: &str, cx: &mut App) {
        let stamp = SyncStamp::of(SyncKind::KeepBreaks, text);
        self.sync_entry(key, stamp, || Cow::Owned(markdown::keep_breaks(text)), cx);
    }

    /// Populates `self.store` for every visible mounted row and queued chip, skipping collapsed
    /// sections and unchanged rows.
    pub(super) fn sync_store(&mut self, cx: &mut Context<Self>) {
        let (harness, mcp_servers) = match self.model.read(cx).entry() {
            Some(entry) => (entry.harness, entry.view.mcp_servers.clone()),
            None => (None, Vec::new()),
        };
        let cwd = self.cwd.clone();
        let naming = Naming {
            harness,
            mcp_servers: &mcp_servers,
            cwd: Some(&cwd),
            titles: None,
        };
        let rows = std::mem::take(&mut self.built.rows);
        for row in &rows {
            self.sync_row(row, naming, cx);
        }
        self.built.rows = rows;
        let queued = std::mem::take(&mut self.queued);
        for (index, message) in queued.iter().enumerate() {
            let text = message
                .prompt_name
                .as_deref()
                .unwrap_or(message.text.as_str());
            self.sync_plain(&format!("queued#{index}"), text, cx);
        }
        self.queued = queued;
    }

    fn sync_row(&mut self, row: &Row, naming: Naming<'_>, cx: &mut App) {
        let id = row.id.as_str();
        match &row.body {
            Body::User(user) if !user.text.is_empty() => {
                if let Some(incoming) = &user.incoming {
                    if !incoming.body.is_empty() {
                        self.sync_keep_breaks(id, &incoming.body, cx);
                    }
                } else if let (Some(review), Some(_)) = (&user.review, &user.prompt) {
                    if let Some(summary) = &review.summary {
                        self.sync_plain(&format!("{id}#summary"), summary, cx);
                    }
                } else if user.prompt.is_some() {
                    if self.open.contains(&format!("{id}#prompt")) {
                        self.sync_plain(&format!("{id}#body"), &user.text, cx);
                    }
                } else {
                    self.sync_plain(id, &user.text, cx);
                }
            }
            Body::GoalIteration { text, .. } => {
                if self.open.contains(&format!("{id}#goal")) {
                    self.sync_plain(id, text, cx);
                }
            }
            Body::Assistant {
                text, streaming, ..
            } => {
                if !streaming || !text.is_empty() {
                    self.sync_raw(id, text, cx);
                }
            }
            Body::Thinking { text } => {
                if self.open.contains(id) {
                    self.sync_plain(&format!("{id}#text"), text, cx);
                }
            }
            Body::Skill {
                body: Some(body), ..
            } => {
                if self.open.contains(id) {
                    self.sync_raw(&format!("{id}#skill"), body, cx);
                }
            }
            Body::Tool(tool) => {
                if self.open.contains(id) {
                    if !tool.input.is_empty() {
                        let stamp = SyncStamp::of_tool(naming.harness, &tool.name, &tool.input);
                        self.sync_entry(
                            &format!("{id}#input"),
                            stamp,
                            || Cow::Owned(markdown::plain(&tool.pretty_input(naming))),
                            cx,
                        );
                    }
                    if let Some(skill) = &tool.skill_body {
                        self.sync_raw(&format!("{id}#skill"), skill, cx);
                    }
                    if let Some(result) = &tool.result {
                        self.sync_plain(&format!("{id}#result"), output_text(result), cx);
                    }
                }
            }
            Body::Sent(sent) => {
                if self.open.contains(id) {
                    self.sync_keep_breaks(&format!("{id}#text"), &sent.text, cx);
                    if let Some(result) = &sent.result {
                        self.sync_plain(&format!("{id}#result"), output_text(result), cx);
                    }
                }
            }
            Body::Group { members, .. } => {
                if self.open.contains(id) {
                    for member in members {
                        self.sync_row(member, naming, cx);
                    }
                }
            }
            Body::Subagent { tool, children, .. } | Body::Agent { tool, children, .. } => {
                if self.open.contains(id) {
                    for child in children {
                        self.sync_row(child, naming, cx);
                    }
                    if let Some(result) = &tool.result {
                        self.sync_plain(&format!("{id}#result"), output_text(result), cx);
                    }
                }
            }
            Body::Error { raw, .. } => {
                if self.open.contains(id) {
                    self.sync_plain(&format!("{id}#raw"), raw, cx);
                }
            }
            Body::Compact {
                summary: Some(summary),
                ..
            } => {
                if self.open.contains(id) {
                    self.sync_raw(&format!("{id}#summary"), summary, cx);
                }
            }
            Body::Exit {
                bad: true,
                remedy: None,
                stderr: Some(stderr),
                ..
            } => {
                self.sync_plain(&format!("{id}#stderr"), stderr, cx);
            }
            _ => {}
        }
    }

    /// Streaming fast path for a `PartialText`-only batch: updates just the tail assistant row
    /// and its `TextViewState`, skipping `rows::build`, `subagents::lines`, `read_plans`,
    /// `place_ready` and `place_goal`.
    fn try_stream_tail(&mut self, cx: &mut Context<Self>) -> bool {
        let (idx, id, text) = {
            let model = self.model.read(cx);
            let Some(entry) = model.entry() else {
                return false;
            };
            let Some(idx) = entry.view.open_assistant_index() else {
                return false;
            };
            let Some(item) = entry.view.items.get(idx) else {
                return false;
            };
            let ItemKind::Assistant { text, .. } = &item.kind else {
                return false;
            };
            if !rows::is_top_level(item) {
                return false;
            }
            (idx, item.id.clone(), text.clone())
        };
        let past_window = |cx: &App, end: usize| {
            self.model.read(cx).entry().is_some_and(|entry| {
                let top_idx = entry.view.items[..idx]
                    .iter()
                    .filter(|it| rows::is_top_level(it))
                    .count();
                top_idx >= end
            })
        };
        let end = self.built.end;
        let Some(last) = self.built.rows.last_mut() else {
            return past_window(cx, end);
        };
        if last.id != id {
            return past_window(cx, end);
        }
        let Body::Assistant {
            text: row_text,
            streaming: true,
            ..
        } = &mut last.body
        else {
            return false;
        };
        *row_text = text.clone();
        self.sync_raw(&id, &text, cx);
        self.rows_rev += 1;
        cx.notify();
        true
    }

    /// `goalEndAnchor`.
    pub(super) fn place_goal(&mut self, cx: &mut Context<Self>) {
        let entry = self.model.read(cx).entry();
        self.goal_before = entry
            .zip(self.goal.as_ref())
            .and_then(|(entry, g)| g.anchor(&entry.view.items, cx));
        cx.notify();
    }

    // Only with a card to place: the anchor reads every edit's input.
    pub(super) fn place_ready(&mut self, cx: &mut Context<Self>) {
        let entry = self.model.read(cx).entry();
        let shows = self.ready.as_ref().is_some_and(|r| r.shows(cx));
        self.ready_before = match (entry, shows) {
            (Some(entry), true) => {
                let busy = store::is_busy(&entry.view);
                rows::anchor(&entry.view.items, busy, &self.cwd).map(str::to_string)
            }
            _ => None,
        };
        cx.notify();
    }

    /// `usePlan`'s phases and mtime for each card: an inline plan parsed once, a doc read once.
    fn read_plans(&mut self, cx: &mut Context<Self>) {
        let plans: Vec<Plan> = (self.built.rows.iter())
            .filter_map(|r| match &r.body {
                Body::Plan(plan) => Some(plan.clone()),
                _ => None,
            })
            .collect();
        for plan in plans {
            let inline = plan.key == rows::INLINE_PLAN_KEY;
            let key = if inline {
                plan.tool_use_id.clone()
            } else {
                plan.key.clone()
            };
            if self.plan_facts.contains_key(&key) {
                continue;
            }
            let doc = plan.text.as_deref().map(|text| plan_doc::parse(text, ""));
            let facts = PlanFacts {
                phases: doc.as_ref().map_or(0, |d| d.phases.len()),
                title: doc.map(|d| d.title),
                mtime: None,
            };
            self.plan_facts.insert(key.clone(), facts);
            if !inline {
                self.read_plan(key, cx);
            }
        }
    }

    fn read_plan(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let path = key.clone();
        let doc = self.io.spawn(async move { client.get_doc(path).await });
        cx.spawn(async move |this, cx| {
            let doc = doc
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let Ok(doc) = doc else {
                return;
            };
            let parsed = plan_doc::parse(&doc.content, &key);
            let facts = PlanFacts {
                phases: parsed.phases.len(),
                title: Some(parsed.title),
                mtime: Some(doc.mtime_ms),
            };
            let _ = this.update(cx, |this, cx| {
                this.plan_facts.insert(key, facts);
                cx.notify();
            });
        })
        .detach();
    }

    fn plan_facts(&self, plan: &Plan) -> Option<&PlanFacts> {
        let key = match plan.key == rows::INLINE_PLAN_KEY {
            true => &plan.tool_use_id,
            false => &plan.key,
        };
        self.plan_facts.get(key)
    }

    /// `PlanCard`'s title: the doc's own, once read.
    pub(super) fn plan_title(&self, plan: &Plan) -> String {
        self.plan_facts(plan)
            .and_then(|f| f.title.clone())
            .unwrap_or_else(|| plan.title.clone())
    }

    /// `PlanCard`'s meta line.
    pub(super) fn plan_meta(&self, plan: &Plan) -> String {
        if plan.superseded {
            return "Plan · superseded".into();
        }
        let facts = self.plan_facts(plan).cloned().unwrap_or_default();
        let phases = (facts.phases > 0).then(|| match facts.phases {
            1 => "1 phase".to_string(),
            n => format!("{n} phases"),
        });
        std::iter::once("Plan".to_string())
            .chain(phases)
            .chain(facts.mtime.map(relative_time))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Rebuilds from the model while keeping the mounted window bounded even when a whole turn
    /// lands in one batch. A `PartialText`-only update patches the tail row in place.
    pub(super) fn on_model(&mut self, cx: &mut Context<Self>) {
        let structural = self.model.read(cx).structural_rev();
        if structural == self.last_structural_rev && self.try_stream_tail(cx) {
            return;
        }
        self.last_structural_rev = structural;
        let prev_last = self.built.last.clone();
        self.retail(prev_last.clone());
        self.rebuild(cx);
        if self.retail(prev_last) {
            self.rebuild(cx);
        }
    }
}
