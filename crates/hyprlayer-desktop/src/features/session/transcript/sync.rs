use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::time::Instant;

use gpui::{App, Context};
use hyprlayer_client::session::transcript::{ItemKind, ToolResult};
use hyprlayer_core::Harness;
use hyprlayer_proto::WireError;
use hyprlayer_ui::markdown;

use super::super::rows::{self, Body, Built, Plan, Row};
use super::super::store;
use super::super::subagents;
use super::super::sync::SyncPhase;
use super::super::tools::Naming;
use super::render::FRESH;
use super::{harness_label, Transcript};
use crate::format::relative_time;
use crate::plan_doc;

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

impl Transcript {
    pub(super) fn rebuild(&mut self, cx: &mut Context<Self>) {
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
        let ctx = rows::Ctx {
            self_id: Some(model.self_id()),
            // `busy={working}`: a pending ask stops the spinners.
            busy: store::is_working(&entry.view),
            naming: Naming {
                harness: entry.harness,
                mcp_servers: &entry.view.mcp_servers,
                cwd: Some(&self.cwd),
            },
            harness_label: harness_label(entry.harness),
            auth_open: store::open_auth_prompt(&entry.view),
            compacting: entry.view.compacting,
            agents: lines.as_ref(),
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
        self.can_withdraw = entry.harness != Some(Harness::Codex);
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
        #[cfg(test)]
        {
            self.store_syncs += 1;
        }
    }

    fn sync_raw(&mut self, key: &str, text: &str, cx: &mut App) {
        let stamp = SyncStamp::of(SyncKind::Raw, text);
        if self.synced.get(key) == Some(&stamp) && self.store.get(key).is_some() {
            return;
        }
        self.store.sync(key, text, cx);
        self.synced.insert(key.to_string(), stamp);
        #[cfg(test)]
        {
            self.store_syncs += 1;
        }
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

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;
    use crate::config::Config;
    use crate::features::session::kept::Kept;
    use crate::features::session::model::Watch;
    use crate::features::session::rows::Body;
    use crate::features::session::store::tests::restored;
    use gpui::AppContext as _;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::SessionEvent;
    use hyprlayer_models::{Rgb, TerminalTheme};
    use hyprlayer_server::streams::SessionFrame;

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[gpui::test]
    fn partial_text_batch_updates_tail_row_without_rebuilding(cx: &mut gpui::TestAppContext) {
        let root = std::env::temp_dir().join(format!("hl-stream-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.stream".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let entry = restored(
            vec![SessionEvent::UserMessage {
                text: "hi".into(),
                stage: None,
                prompt_name: None,
                client_message_id: None,
                author: None,
            }],
            true,
        );

        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                None,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        // Opening PartialText creates a new streaming assistant row (structural).
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::PartialText {
                    text: "Hello".into(),
                    parent_id: None,
                })],
                cx,
            );
        });
        cx.run_until_parked();

        let (tail_id, rebuilds_before, struct_before, stream_before) = cx.read(|cx| {
            let tail_id = transcript
                .read(cx)
                .built
                .rows
                .last()
                .expect("tail assistant row")
                .id
                .clone();
            (
                tail_id,
                transcript.read(cx).built_at,
                model.read(cx).structural_rev(),
                model.read(cx).stream_rev(),
            )
        });

        // A batch of PartialText deltas into the open row must take the streaming fast path.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![
                    SessionFrame::Bare(SessionEvent::PartialText {
                        text: " world".into(),
                        parent_id: None,
                    }),
                    SessionFrame::Bare(SessionEvent::PartialText {
                        text: "!".into(),
                        parent_id: None,
                    }),
                ],
                cx,
            );
        });
        cx.run_until_parked();

        cx.read(|cx| {
            assert_eq!(model.read(cx).structural_rev(), struct_before);
            assert_eq!(model.read(cx).stream_rev(), stream_before + 1);
            let t = transcript.read(cx);
            assert_eq!(t.built_at, rebuilds_before);
            let last = t.built.rows.last().expect("tail row");
            assert_eq!(last.id, tail_id);
            match &last.body {
                Body::Assistant {
                    text, streaming, ..
                } => {
                    assert_eq!(text, "Hello world!");
                    assert!(streaming);
                }
                other => panic!("expected streaming assistant row, got {other:?}"),
            }
            let rendered = t
                .store
                .get(&tail_id)
                .expect("tail TextViewState synced")
                .read(cx)
                .rendered_text()
                .as_str()
                .trim_end()
                .to_string();
            assert_eq!(rendered, "Hello world!");
        });

        // A structural event (TurnDone) advances structural_rev and triggers a full rebuild.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::TurnDone {
                    cost_usd: None,
                    num_turns: None,
                    context_tokens: None,
                    turn_status: None,
                    thread_tokens: None,
                })],
                cx,
            );
        });
        cx.run_until_parked();

        cx.read(|cx| {
            assert_eq!(model.read(cx).structural_rev(), struct_before + 1);
            let t = transcript.read(cx);
            assert_eq!(t.built_at, rebuilds_before + 1);
            match &t.built.rows.last().expect("tail row").body {
                Body::Assistant { streaming, .. } => assert!(!streaming),
                other => panic!("expected finalized assistant row, got {other:?}"),
            }
        });
    }

    #[gpui::test]
    fn partial_text_grows_mounted_assistant_when_hidden_task_update_follows(
        cx: &mut gpui::TestAppContext,
    ) {
        let root =
            std::env::temp_dir().join(format!("hl-stream-hidden-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.stream.hidden".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let entry = restored(
            vec![SessionEvent::UserMessage {
                text: "hi".into(),
                stage: None,
                prompt_name: None,
                client_message_id: None,
                author: None,
            }],
            true,
        );

        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                None,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        // Mount an open streaming assistant row.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::PartialText {
                    text: "Hello".into(),
                    parent_id: None,
                })],
                cx,
            );
        });
        cx.run_until_parked();

        let tail_id = cx.read(|cx| {
            transcript
                .read(cx)
                .built
                .rows
                .last()
                .expect("mounted assistant row")
                .id
                .clone()
        });

        // Reader is scrolled up with the window held at the open assistant row.
        transcript.update(cx, |t, _| {
            t.stuck = false;
            t.until = Some(tail_id.clone());
        });

        // A background TaskUpdate appends past `until` without closing the open assistant,
        // making `built.hidden()` true while the assistant row remains mounted at the tail.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::BackgroundTaskUpdate {
                    task_id: "bg-1".into(),
                    tool_use_id: Some("tu-bg".into()),
                    status: "completed".into(),
                })],
                cx,
            );
        });
        cx.run_until_parked();

        let (rebuilds_before, struct_before, stream_before) = cx.read(|cx| {
            let t = transcript.read(cx);
            assert!(t.built.hidden());
            assert_eq!(t.built.rows.last().expect("tail row").id, tail_id);
            (
                t.built_at,
                model.read(cx).structural_rev(),
                model.read(cx).stream_rev(),
            )
        });

        // Later PartialText deltas must still grow the mounted assistant row via the fast path.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![
                    SessionFrame::Bare(SessionEvent::PartialText {
                        text: " world".into(),
                        parent_id: None,
                    }),
                    SessionFrame::Bare(SessionEvent::PartialText {
                        text: "!".into(),
                        parent_id: None,
                    }),
                ],
                cx,
            );
        });
        cx.run_until_parked();

        cx.read(|cx| {
            assert_eq!(model.read(cx).structural_rev(), struct_before);
            assert_eq!(model.read(cx).stream_rev(), stream_before + 1);
            let t = transcript.read(cx);
            assert_eq!(t.built_at, rebuilds_before);
            assert!(t.built.hidden());
            let last = t.built.rows.last().expect("tail row");
            assert_eq!(last.id, tail_id);
            match &last.body {
                Body::Assistant {
                    text, streaming, ..
                } => {
                    assert_eq!(text, "Hello world!");
                    assert!(streaming);
                }
                other => panic!("expected streaming assistant row, got {other:?}"),
            }
            let rendered = t
                .store
                .get(&tail_id)
                .expect("tail TextViewState synced")
                .read(cx)
                .rendered_text()
                .as_str()
                .trim_end()
                .to_string();
            assert_eq!(rendered, "Hello world!");
        });
    }

    #[gpui::test]
    fn partial_text_rebuilds_when_mounted_assistant_is_not_last_row(cx: &mut gpui::TestAppContext) {
        let root =
            std::env::temp_dir().join(format!("hl-stream-non-tail-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config =
            Config::new("test.stream.nontail".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let entry = restored(
            vec![SessionEvent::UserMessage {
                text: "hi".into(),
                stage: None,
                prompt_name: None,
                client_message_id: None,
                author: None,
            }],
            true,
        );

        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                None,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        // Mount an open streaming assistant followed by a ProtocolError so the assistant is mounted
        // but no longer the last mounted row.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::PartialText {
                    text: "Hello".into(),
                    parent_id: None,
                })],
                cx,
            );
        });
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::ProtocolError {
                    detail: "transient".into(),
                    raw: "{}".into(),
                })],
                cx,
            );
        });
        cx.run_until_parked();

        let (assistant_id, error_id) = cx.read(|cx| {
            let rows = &transcript.read(cx).built.rows;
            let assistant = rows
                .iter()
                .find(|r| matches!(r.body, Body::Assistant { .. }))
                .expect("mounted assistant row")
                .id
                .clone();
            let last = rows.last().expect("mounted protocol error row").id.clone();
            assert_ne!(assistant, last);
            (assistant, last)
        });

        // Hold the window at the ProtocolError and append a hidden BackgroundTaskUpdate so
        // `built.hidden()` is true while the open assistant is still inside the mounted window.
        transcript.update(cx, |t, _| {
            t.stuck = false;
            t.until = Some(error_id.clone());
        });
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::BackgroundTaskUpdate {
                    task_id: "bg-1".into(),
                    tool_use_id: Some("tu-bg".into()),
                    status: "completed".into(),
                })],
                cx,
            );
        });
        cx.run_until_parked();

        let rebuilds_before = cx.read(|cx| {
            let t = transcript.read(cx);
            assert!(t.built.hidden());
            t.built_at
        });

        // A later PartialText delta must rebuild instead of being dropped by `built.hidden()`.
        model.update(cx, |m, cx| {
            m.drain_frames_for_test(
                vec![SessionFrame::Bare(SessionEvent::PartialText {
                    text: " world".into(),
                    parent_id: None,
                })],
                cx,
            );
        });
        cx.run_until_parked();

        cx.read(|cx| {
            let t = transcript.read(cx);
            assert_eq!(t.built_at, rebuilds_before + 1);
            let row = t
                .built
                .rows
                .iter()
                .find(|r| r.id == assistant_id)
                .expect("assistant row stays mounted");
            match &row.body {
                Body::Assistant { text, .. } => assert_eq!(text, "Hello world"),
                other => panic!("expected assistant row, got {other:?}"),
            }
        });
    }

    #[gpui::test]
    fn collapsed_thinking_skips_sync_until_opened_and_unchanged_rows_skip_re_escape(
        cx: &mut gpui::TestAppContext,
    ) {
        let root = std::env::temp_dir().join(format!("hl-sync-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.sync".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let entry = restored(
            vec![
                SessionEvent::UserMessage {
                    text: "explain *markdown*".into(),
                    stage: None,
                    prompt_name: None,
                    client_message_id: None,
                    author: None,
                },
                SessionEvent::Thinking {
                    text: "deep *thought*".into(),
                    parent_id: None,
                },
                SessionEvent::AssistantText {
                    text: "Final answer".into(),
                    parent_id: None,
                    injected: false,
                    auth_required: false,
                },
            ],
            false,
        );
        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                None,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        let (thinking_id, syncs_after_init) = cx.read(|cx| {
            let t = transcript.read(cx);
            let thinking_id = t
                .built
                .rows
                .iter()
                .find(|r| matches!(r.body, Body::Thinking { .. }))
                .expect("thinking row")
                .id
                .clone();
            // Collapsed thinking must NOT be synced into the markdown store.
            assert!(t.store.get(&format!("{thinking_id}#text")).is_none());
            // User + Assistant were synced (2 entries).
            assert_eq!(t.store_syncs, 2);
            (thinking_id, t.store_syncs)
        });

        // Rebuilding with unchanged content must skip re-escaping every existing row.
        transcript.update(cx, |t, cx| t.rebuild(cx));
        cx.read(|cx| {
            assert_eq!(transcript.read(cx).store_syncs, syncs_after_init);
        });

        // Opening the thinking block syncs only that thinking block.
        transcript.update(cx, |t, cx| t.toggle(&thinking_id, cx));
        cx.read(|cx| {
            let t = transcript.read(cx);
            assert_eq!(t.store_syncs, syncs_after_init + 1);
            let rendered = t
                .store
                .get(&format!("{thinking_id}#text"))
                .expect("thinking synced once opened")
                .read(cx)
                .rendered_text()
                .as_str()
                .trim_end()
                .to_string();
            assert_eq!(rendered, "deep *thought*");
        });
    }
}
