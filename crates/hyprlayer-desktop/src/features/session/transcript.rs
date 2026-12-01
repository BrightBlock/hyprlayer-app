//! The transcript: the newest window of rows (`rows::TAIL_ITEMS`, as the web's tail) mounted in
//! one scrolled container, so a selection spans every mounted row (`markdown/tests.rs`). It follows
//! the tail while the user hasn't scrolled up, and "Show earlier" grows the window by a page.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, img, relative, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollEvent, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::Sizable as _;
use hyprlayer_client::session::transcript::{Attachment, AttachmentKind, ToolResult};
use hyprlayer_core::Harness;
use hyprlayer_models::Workstream;
use hyprlayer_ui::button::{button, sm, Variant};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use hyprlayer_ui::{code, fonts, markdown};
use serde_json::{json, Value};

use super::model::SessionModel;
use super::ready::{self, Card, Ready};
use super::rows::{self, Ask, Body, Built, Permission, Plan, Row, Status, Tool, User};
use super::store::{self, QueuedMessage};
use super::sync::SyncPhase;
use super::tools::{base_name, Naming};
use crate::features::{changes, review};
use crate::keymap;

/// `RESTICK_PX`: scrolling back within this of the bottom follows the tail again.
const RESTICK: f32 = 24.0;

pub enum TranscriptEvent {
    /// A plan card asked for its preview beside the transcript (Decision 4).
    Preview(Plan),
}

impl EventEmitter<TranscriptEvent> for Transcript {}

pub struct Transcript {
    model: Entity<SessionModel>,
    ready: Entity<Ready>,
    /// The user item the ready card sits before; `None` puts it last.
    ready_before: Option<String>,
    cwd: String,
    store: markdown::Store,
    scroll: ScrollHandle,
    built: Built,
    queued: Vec<QueuedMessage>,
    can_withdraw: bool,
    /// The row index the "new from" line sits above, and the device.
    divider: Option<(usize, String)>,
    /// Another device's turns are held: a placeholder shows where they will land.
    held: bool,
    stuck: bool,
    recheck: bool,
    open: HashSet<String>,
    /// After "Show earlier", the row that keeps its place on screen.
    anchor: Option<String>,
    /// Bumped per rebuild; `painted` is the one the last frame drew.
    built_at: u64,
    painted: u64,
    _subscriptions: Vec<Subscription>,
}

pub fn harness_label(harness: Option<Harness>) -> &'static str {
    match harness {
        Some(Harness::Codex) => "Codex",
        Some(Harness::Opencode) => "OpenCode",
        Some(Harness::Claude) => "Claude Code",
        None => "The agent",
    }
}

impl Transcript {
    pub fn new(
        model: Entity<SessionModel>,
        ready: Entity<Ready>,
        cwd: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&model, |this, _, cx| this.rebuild(cx)),
            cx.observe(&ready, |this, _, cx| this.place_ready(cx)),
        ];
        let mut this = Self {
            model,
            ready,
            ready_before: None,
            cwd,
            store: markdown::Store::default(),
            scroll: ScrollHandle::new(),
            built: Built::default(),
            queued: Vec::new(),
            can_withdraw: true,
            divider: None,
            held: false,
            stuck: true,
            recheck: false,
            open: HashSet::new(),
            anchor: None,
            built_at: 0,
            painted: 0,
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Some(entry) = model.entry() else {
            self.built = Built::default();
            cx.notify();
            return;
        };
        let ctx = rows::Ctx {
            self_id: Some(model.self_id()),
            busy: store::is_busy(&entry.view),
            naming: Naming {
                harness: entry.harness,
                mcp_servers: &entry.view.mcp_servers,
                cwd: Some(&self.cwd),
            },
            harness_label: harness_label(entry.harness),
            auth_open: store::open_auth_prompt(&entry.view),
        };
        let built = rows::build(&entry.view.items, self.built.first.as_deref(), ctx);
        self.divider = entry.divider.as_ref().and_then(|d| {
            rows::divider_at(&built.rows, &entry.view.items, d.seq).map(|at| (at, d.device.clone()))
        });
        self.held = entry.sync.as_ref().is_some_and(|s| {
            s.phase != SyncPhase::InSync
                && s.working_device.is_none()
                && (s.remote_rev > s.local_rev || !s.pending_turns.is_empty())
        });
        self.queued = entry.queued.clone();
        self.can_withdraw = entry.harness != Some(Harness::Codex);
        let mounted = rows::mounted_ids(&built.rows);
        self.store.retain(|key| {
            let owner = key.split('#').next().unwrap_or(key);
            owner == "queued" || mounted.contains(owner)
        });
        self.built = built;
        self.built_at += 1;
        self.place_ready(cx);
    }

    // Only with a card to place: the anchor reads every edit's input.
    fn place_ready(&mut self, cx: &mut Context<Self>) {
        let entry = self.model.read(cx).entry();
        self.ready_before = match (entry, self.ready.read(cx).card()) {
            (Some(entry), Some(_)) => {
                let busy = store::is_busy(&entry.view);
                ready::anchor(&entry.view.items, busy, &self.cwd).map(str::to_string)
            }
            _ => None,
        };
        cx.notify();
    }

    /// Follows the tail again, as a send does.
    pub fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.stuck = true;
        cx.notify();
    }

    /// The rows the last frame drew; `None` while newer ones wait for a frame.
    pub fn painted_rows(&self) -> Option<&[Row]> {
        (self.painted == self.built_at).then_some(self.built.rows.as_slice())
    }

    /// The rendered rows for the drive bridge and the E2E.
    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "ready": self.ready.read(cx).card(),
            "readyBefore": self.ready_before,
            "rows": self.built.rows.iter().map(|r| {
                let mut row = json!({ "kind": r.kind(), "id": r.id, "text": r.summary() });
                if r.auth_prompt() {
                    row["auth"] = json!(true);
                }
                row
            }).collect::<Vec<_>>(),
            "window": {
                "start": self.built.start,
                "topLevel": self.built.top_level,
                "first": self.built.first,
            },
            "following": self.stuck,
            "painted": self.painted == self.built_at,
        })
    }

    fn show_earlier(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Some(entry) = model.entry() else {
            return;
        };
        let top: Vec<&str> = entry
            .view
            .items
            .iter()
            .filter(|it| rows::is_top_level(it))
            .map(|it| it.id.as_str())
            .collect();
        let start = self.built.start.saturating_sub(rows::EARLIER_ITEMS);
        self.anchor = self.built.rows.first().map(|r| r.id.clone());
        self.built.first = top.get(start).map(|id| id.to_string());
        self.stuck = false;
        self.rebuild(cx);
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.open.remove(id) {
            self.open.insert(id.to_string());
        }
        cx.notify();
    }

    fn toggler(
        &self,
        key: String,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let this = cx.weak_entity();
        move |_, _, cx| {
            let _ = this.update(cx, |this, cx| this.toggle(&key, cx));
        }
    }

    fn md(&mut self, key: &str, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let state = self.store.sync(key, text, cx);
        div()
            .w_full()
            .min_w_0()
            .child(markdown::view(&state, cx))
            .into_any_element()
    }

    fn plain(&mut self, key: &str, text: &str, cx: &mut Context<Self>) -> AnyElement {
        self.md(key, &markdown::plain(text), cx)
    }

    fn code(&mut self, key: &str, lang: &str, text: &str, cx: &mut Context<Self>) -> AnyElement {
        div()
            .w_full()
            .min_w_0()
            .child(code::block(&mut self.store, key, lang, text, cx))
            .into_any_element()
    }

    /// The kind-to-renderer table.
    fn row(&mut self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id.as_str();
        match &row.body {
            Body::User(user) => self.user(id, user, cx),
            Body::GoalIteration { text } => self.goal_iteration(id, text, cx),
            Body::Assistant {
                text,
                streaming,
                auth_prompt,
            } => {
                let text = self.assistant(id, text, *streaming, cx);
                if !auth_prompt {
                    return text;
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.))
                    .child(text)
                    .child(self.auth_card(id, cx))
                    .into_any_element()
            }
            Body::Thinking { text } => self.thinking(id, text, cx),
            Body::Skill { name, body } => self.skill(id, name, body.as_deref(), cx),
            Body::Tool(tool) => self.tool(id, tool, cx),
            Body::Group {
                label,
                running,
                failed,
                members,
            } => self.group(id, label, *running, *failed, members, cx),
            Body::Subagent {
                tool,
                tools,
                running,
                children,
            } => self.subagent(id, tool, *tools, *running, children, cx),
            Body::Plan(plan) => self.plan(plan, cx),
            Body::Permission(permission) => self.permission(permission, cx),
            Body::Error { detail, raw } => self.error(id, detail, raw, cx),
            Body::Compact { label, summary } => self.compact(id, label, summary.as_deref(), cx),
            Body::Divider { label } => boundary(label, tokens(cx).ink_dim, cx),
            Body::QueuedCommand { label, detail } => {
                let t = tokens(cx);
                step_static(cx)
                    .child(div().size(zpx(8.)).rounded_full().bg(t.accent))
                    .child(icon(Key::Retry, Size::Xs).text_color(t.ink_dim))
                    .child(
                        div()
                            .font_family(fonts::MONO)
                            .text_color(t.ink)
                            .child(label.clone()),
                    )
                    .when_some(detail.clone(), |el, d| {
                        el.child(div().min_w_0().truncate().text_color(t.ink_dim).child(d))
                    })
                    .into_any_element()
            }
            Body::NativeContinuation { lead, reason } => {
                let t = tokens(cx);
                step_static(cx)
                    .child(icon(Key::Retry, Size::Xs).text_color(t.ink_dim))
                    .child(div().text_color(t.ink).child(lead.clone()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(t.ink_dim)
                            .child(reason.clone()),
                    )
                    .into_any_element()
            }
            Body::Exit {
                label,
                bad,
                remedy,
                stderr,
                auth_prompt,
            } => {
                let exit = self.exit(id, label, *bad, remedy.as_deref(), stderr.as_deref(), cx);
                if !auth_prompt {
                    return exit;
                }
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(zpx(10.))
                    .child(exit)
                    .child(tracked(format!("auth:{id}"), self.auth_actions(id)))
                    .into_any_element()
            }
            Body::Interrupted => notice("Turn interrupted", false, cx).into_any_element(),
        }
    }

    fn user(&mut self, id: &str, user: &User, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let mut bubble = div()
            .max_w(relative(0.85))
            .min_w_0()
            .flex()
            .flex_col()
            .gap(zpx(6.))
            .rounded(zpx(8.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .px(zpx(14.))
            .py(zpx(10.));
        if let Some(device) = &user.from {
            bubble = bubble.child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(4.))
                    .typed(Type::Tag)
                    .text_color(t.info)
                    .child(icon(Key::Device, Size::Xs))
                    .child(format!("from {device}")),
            );
        }
        if let Some(stage) = &user.stage {
            bubble = bubble.child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(stage.to_uppercase()),
            );
        }
        if !user.text.is_empty() {
            let body = if let Some(incoming) = &user.incoming {
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(4.))
                    .child(
                        div()
                            .typed(Type::Ui)
                            .text_color(t.ink)
                            .child(incoming.title.clone()),
                    )
                    .child(self.plain(id, &incoming.body, cx))
                    .into_any_element()
            } else if let (Some(review), Some(_)) = (&user.review, &user.prompt) {
                self.review(id, review, cx)
            } else if let Some(name) = &user.prompt {
                self.prompt_card(id, name, &user.text, cx)
            } else {
                self.plain(id, &user.text, cx)
            };
            bubble = bubble.child(body);
        }
        if !user.attachments.is_empty() {
            bubble = bubble.child(attachments(&user.attachments, cx));
        }
        div()
            .flex()
            .flex_col()
            .items_end()
            .child(bubble)
            .into_any_element()
    }

    fn prompt_card(
        &mut self,
        id: &str,
        name: &str,
        body: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let key = format!("{id}#prompt");
        let open = self.open.contains(&key);
        let lines = body.split('\n').count();
        let header = step(&key, cx)
            .on_click(self.toggler(key.clone(), cx))
            .child(icon(Key::Send, Size::Xs).text_color(t.accent))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(t.ink)
                    .child(name.to_string()),
            )
            .child(div().text_color(t.ink_dim).child(format!(
                "{lines} {}",
                if lines == 1 { "line" } else { "lines" }
            )))
            .child(chevron(open, cx));
        div()
            .flex()
            .flex_col()
            .child(header)
            .when(open, |el| {
                el.child(self.plain(&format!("{id}#body"), body, cx))
            })
            .into_any_element()
    }

    fn review(&mut self, id: &str, review: &rows::Review, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let comments = if review.count == 1 {
            "comment"
        } else {
            "comments"
        };
        let mut card = div().flex().flex_col().gap(zpx(8.)).typed(Type::Ui).child(
            div()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .text_color(t.ink)
                .child(icon(Key::Review, Size::Xs).text_color(t.accent))
                .child(format!(
                    "Review · Changes requested · {} / {} viewed · {} {comments}",
                    review.viewed, review.files, review.count
                )),
        );
        if let Some(summary) = &review.summary {
            card = card.child(self.plain(&format!("{id}#summary"), summary, cx));
        }
        let items = review.items.iter().map(|item| {
            div()
                .flex()
                .gap(zpx(8.))
                .h(zpx(24.))
                .items_center()
                .child(
                    div()
                        .font_family(fonts::MONO)
                        .typed(Type::Meta)
                        .text_color(t.ink_2)
                        .child(format!("{}:{}", item.path, item.line)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink)
                        .child(item.body.lines().next().unwrap_or_default().to_string()),
                )
        });
        card.child(
            div()
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(6.))
                .children(items),
        )
        .into_any_element()
    }

    fn goal_iteration(&mut self, id: &str, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let key = format!("{id}#goal");
        let open = self.open.contains(&key);
        let t = tokens(cx);
        div()
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .child(
                div()
                    .id(SharedString::from(key.clone()))
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .on_click(self.toggler(key.clone(), cx))
                    .child(rule(t.edge))
                    .child("GOAL ITERATION")
                    .child(rule(t.edge))
                    .child(if open { "HIDE PROMPT" } else { "SHOW PROMPT" }),
            )
            .when(open, |el| el.child(self.plain(id, text, cx)))
            .into_any_element()
    }

    fn assistant(
        &mut self,
        id: &str,
        text: &str,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        if text.is_empty() && streaming {
            return div()
                .typed(Type::BodyLg)
                .text_color(t.ink_dim)
                .child("…")
                .into_any_element();
        }
        self.md(id, text, cx)
    }

    fn thinking(&mut self, id: &str, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(
                step(&format!("{id}#toggle"), cx)
                    .on_click(self.toggler(id.to_string(), cx))
                    .text_color(t.ink_dim)
                    .child(div().w(zpx(8.)).child("∴"))
                    .child(div().italic().child("Thinking"))
                    .child(chevron(open, cx)),
            )
            .when(open, |el| {
                el.child(
                    div()
                        .mt(zpx(4.))
                        .border_l_1()
                        .border_color(t.edge)
                        .pl(zpx(12.))
                        .italic()
                        .text_color(t.ink_dim)
                        .child(self.plain(&format!("{id}#text"), text, cx)),
                )
            })
            .into_any_element()
    }

    fn skill(
        &mut self,
        id: &str,
        name: &str,
        body: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let mut header = step(&format!("{id}#toggle"), cx)
            .child(icon(Key::Send, Size::Xs).text_color(t.accent))
            .child(div().text_color(t.ink).child(name.to_string()));
        if body.is_some() {
            header = header
                .on_click(self.toggler(id.to_string(), cx))
                .child(chevron(open, cx));
        }
        div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(header)
            .when_some(body.filter(|_| open), |el, body| {
                el.child(
                    div()
                        .mt(zpx(4.))
                        .border_l_1()
                        .border_color(t.edge)
                        .pl(zpx(12.))
                        .child(self.md(&format!("{id}#skill"), body, cx)),
                )
            })
            .into_any_element()
    }

    fn tool_header(
        &self,
        id: &str,
        tool: &Tool,
        extra: Option<String>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let t = tokens(cx);
        let open = self.open.contains(id);
        step(&format!("{id}#toggle"), cx)
            .on_click(self.toggler(id.to_string(), cx))
            .child(status_dot(tool.status, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(zpx(8.))
                    .font_family(fonts::MONO)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(t.ink)
                            .child(tool.label.clone()),
                    )
                    .when_some(tool.file.clone(), |el, file| el.child(file_chip(&file, cx)))
                    .when(!tool.args.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(t.ink_dim)
                                .child(format!("({})", tool.args)),
                        )
                    }),
            )
            .when_some(extra, |el, extra| {
                el.child(div().flex_shrink_0().text_color(t.ink_dim).child(extra))
            })
            .child(chevron(open, cx))
    }

    fn tool(&mut self, id: &str, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let header = self.tool_header(id, tool, None, cx);
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if !open {
            if let Some(line) = &tool.line {
                let failed = tool.status == Status::Failed;
                block = block.child(
                    div()
                        .flex()
                        .gap(zpx(8.))
                        .pl(zpx(16.))
                        .font_family(fonts::MONO)
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(div().text_color(t.ink_4).child("⎿"))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(failed, |el| el.text_color(t.bad))
                                .child(line.text.clone()),
                        )
                        .when(line.more > 0, |el| {
                            el.child(
                                div()
                                    .text_color(t.ink_4)
                                    .child(format!("… +{} lines", line.more)),
                            )
                        }),
                );
            }
            return block.into_any_element();
        }
        let mut body = div()
            .mt(zpx(4.))
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .border_l_1()
            .border_color(t.edge)
            .pl(zpx(12.));
        if !tool.input.is_empty() {
            body = body.child(self.code(&format!("{id}#input"), "json", &tool.input, cx));
        }
        if let Some(skill) = &tool.skill_body {
            body = body
                .child(
                    div()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child("SKILL INSTRUCTIONS"),
                )
                .child(self.md(&format!("{id}#skill"), skill, cx));
        }
        if let Some(result) = &tool.result {
            body = body.child(self.output(&format!("{id}#result"), result, cx));
        }
        block.child(body).into_any_element()
    }

    fn output(&mut self, key: &str, result: &ToolResult, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let text = if !result.content.is_empty() {
            result.content.as_str()
        } else if result.is_error {
            "(error, no output)"
        } else {
            "(no output)"
        };
        let code = self.code(key, "", text, cx);
        div()
            .when(result.is_error, |el| el.text_color(t.bad))
            .child(code)
            .into_any_element()
    }

    fn group(
        &mut self,
        id: &str,
        label: &str,
        running: bool,
        failed: usize,
        members: &[Row],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let header = step(&format!("{id}#toggle"), cx)
            .on_click(self.toggler(id.to_string(), cx))
            .text_color(t.ink_dim)
            .child(if running {
                icon(Key::Loading, Size::Xs)
            } else {
                icon(Key::Console, Size::Xs)
            })
            .child(div().min_w_0().truncate().child(label.to_string()))
            .when(failed > 0, |el| {
                el.child(div().text_color(t.bad).child(format!("· {failed} failed")))
            })
            .child(chevron(open, cx));
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if open {
            let mut list = div()
                .mt(zpx(4.))
                .flex()
                .flex_col()
                .gap(zpx(4.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.));
            for member in members {
                list = list.child(self.row(member, cx));
            }
            block = block.child(list);
        }
        block.into_any_element()
    }

    fn subagent(
        &mut self,
        id: &str,
        tool: &Tool,
        tools: usize,
        running: bool,
        children: &[Row],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let extra = (tools > 0).then(|| {
            format!(
                "{tools} tool{}{}",
                if tools == 1 { "" } else { "s" },
                if running { " · working…" } else { "" }
            )
        });
        let header = self.tool_header(id, tool, extra, cx);
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if open {
            let mut list = div()
                .mt(zpx(4.))
                .flex()
                .flex_col()
                .gap(zpx(8.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.));
            for child in children {
                list = list.child(self.row(child, cx));
            }
            if let Some(result) = &tool.result {
                list = list
                    .child(
                        div()
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child("RESULT"),
                    )
                    .child(self.output(&format!("{id}#result"), result, cx));
            }
            block = block.child(list);
        }
        block.into_any_element()
    }

    fn plan(&mut self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let card_id = format!("plan:{}", plan.tool_use_id);
        let meta = if plan.superseded {
            "Plan · superseded"
        } else {
            "Plan"
        };
        let clicked = plan.clone();
        tracked(
            card_id.clone(),
            div()
                .id(SharedString::from(card_id))
                .relative()
                .max_w(zpx(420.))
                .flex()
                .items_center()
                .gap(zpx(10.))
                .rounded(zpx(10.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .px(zpx(13.))
                .py(zpx(11.))
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(TranscriptEvent::Preview(clicked.clone()))
                }))
                .child(icon(Key::Doc, Size::Md).text_color(t.ink_dim))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Body)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(plan.title.clone()),
                        )
                        .child(div().typed(Type::Meta).text_color(t.ink_4).child(meta)),
                )
                .child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_4)
                        .child("click to preview →"),
                ),
        )
        .into_any_element()
    }

    fn permission(&mut self, p: &Permission, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        match p.ask {
            Ask::Expired | Ask::Denied => {
                let tail = if p.ask == Ask::Expired {
                    "· expired"
                } else {
                    "· denied"
                };
                return div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Permissions, Size::Xs))
                    .child(
                        div()
                            .font_family(fonts::MONO)
                            .text_color(t.ink)
                            .child(p.label.clone()),
                    )
                    .when(p.ask == Ask::Expired && !p.summary.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                .child(p.summary.clone()),
                        )
                    })
                    .child(tail)
                    .into_any_element();
            }
            Ask::Open => {}
        }
        let rid = p.request_id.clone();
        let button = |suffix: &str| format!("permission:{rid}:{suffix}");
        let model = self.model.clone();
        let (allow, session, deny) = (model.clone(), model.clone(), model);
        let (r1, r2, r3, tool) = (rid.clone(), rid.clone(), rid.clone(), p.tool_name.clone());
        let detail = match &p.file {
            Some(file) => file_chip(file, cx).into_any_element(),
            None => div()
                .min_w_0()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(p.summary.clone())
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(10.))
            .rounded(zpx(10.))
            .border_1()
            .border_color(t.warn.opacity(0.4))
            .bg(t.warn.opacity(0.06))
            .p(zpx(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .text_color(t.warn)
                    .child(icon(Key::Permissions, Size::Sm))
                    .child(
                        div()
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child("Permission required"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .rounded(zpx(6.))
                    .border_1()
                    .border_color(t.warn.opacity(0.2))
                    .bg(t.surface.opacity(0.4))
                    .px(zpx(10.))
                    .py(zpx(8.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .child(p.label.clone()),
                    )
                    .child(detail),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(zpx(8.))
                    .child(tracked(
                        button("allow"),
                        Button::new(SharedString::from(button("allow")))
                            .relative()
                            .label("Allow once")
                            .primary()
                            .small()
                            .on_click(move |_, _, cx| {
                                allow.update(cx, |m, cx| m.respond_permission(&r1, true, None, cx))
                            }),
                    ))
                    .child(tracked(
                        button("session"),
                        Button::new(SharedString::from(button("session")))
                            .relative()
                            .label("Allow for this agent")
                            .small()
                            .on_click(move |_, _, cx| {
                                session.update(cx, |m, cx| m.allow_for_session(&r2, &tool, cx))
                            }),
                    ))
                    .child(tracked(
                        button("deny"),
                        Button::new(SharedString::from(button("deny")))
                            .relative()
                            .label("Deny")
                            .danger()
                            .small()
                            .on_click(move |_, _, cx| {
                                deny.update(cx, |m, cx| m.respond_permission(&r3, false, None, cx))
                            }),
                    )),
            )
            .into_any_element()
    }

    /// `AuthPromptCard`; GPUI has no harness settings yet, so Retry is its one action.
    fn auth_card(&self, id: &str, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let label = self
            .model
            .read(cx)
            .entry()
            .map(|e| harness_label(e.harness));
        tracked(
            format!("auth:{id}"),
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(zpx(10.))
                .rounded(zpx(10.))
                .border_1()
                .border_color(t.warn.opacity(0.4))
                .bg(t.warn.opacity(0.06))
                .p(zpx(14.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.))
                        .text_color(t.warn)
                        .child(icon(Key::Lock, Size::Sm))
                        .child(
                            div().typed(Type::Body).text_color(t.ink).child(format!(
                                "{} couldn't sign in",
                                label.unwrap_or("The agent")
                            )),
                        ),
                )
                .child(self.auth_actions(id)),
        )
        .into_any_element()
    }

    fn auth_actions(&self, id: &str) -> gpui::Div {
        let retry = format!("auth:{id}:retry");
        let model = self.model.clone();
        div()
            .relative()
            .flex()
            .flex_wrap()
            .gap(zpx(8.))
            .child(tracked(
                retry.clone(),
                Button::new(SharedString::from(retry))
                    .relative()
                    .label("Retry")
                    .primary()
                    .small()
                    .on_click(move |_, _, cx| model.update(cx, |m, cx| m.retry_auth(cx))),
            ))
    }

    fn error(&mut self, id: &str, detail: &str, raw: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        div()
            .flex()
            .flex_col()
            .rounded(zpx(6.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .child(
                div()
                    .id(SharedString::from(format!("{id}#toggle")))
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .px(zpx(12.))
                    .py(zpx(8.))
                    .cursor_pointer()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .on_click(self.toggler(id.to_string(), cx))
                    .child(icon(Key::Warning, Size::Xs).text_color(t.warn))
                    .child(div().flex_1().min_w_0().child(detail.to_string()))
                    .child(chevron(open, cx)),
            )
            .when(open, |el| {
                el.child(
                    div()
                        .border_t_1()
                        .border_color(t.edge)
                        .px(zpx(12.))
                        .py(zpx(8.))
                        .child(self.code(&format!("{id}#raw"), "", raw, cx)),
                )
            })
            .into_any_element()
    }

    fn compact(
        &mut self,
        id: &str,
        label: &str,
        summary: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let mut line = div()
            .id(SharedString::from(format!("{id}#toggle")))
            .flex()
            .items_center()
            .gap(zpx(8.))
            .typed(Type::Label)
            .text_color(t.ink_dim)
            .child(rule(t.edge))
            .child(label.to_uppercase());
        if summary.is_some() {
            line = line
                .cursor_pointer()
                .on_click(self.toggler(id.to_string(), cx))
                .child(chevron(open, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .child(line.child(rule(t.edge)))
            .when_some(summary.filter(|_| open), |el, summary| {
                el.child(
                    div()
                        .rounded(zpx(6.))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .p(zpx(12.))
                        .child(self.md(&format!("{id}#summary"), summary, cx)),
                )
            })
            .into_any_element()
    }

    fn exit(
        &mut self,
        id: &str,
        label: &str,
        bad: bool,
        remedy: Option<&str>,
        stderr: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let mut card = notice(label, bad, cx);
        if let Some(remedy) = remedy {
            card = card.child(
                div()
                    .text_center()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(remedy.to_string()),
            );
        }
        if let Some(stderr) = stderr {
            card = card.child(self.code(&format!("{id}#stderr"), "", stderr, cx));
        }
        card.into_any_element()
    }

    fn queued_chip(
        &mut self,
        index: usize,
        message: &QueuedMessage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let state = if message.client_message_id.is_some() {
            "Steering"
        } else if message.undelivered {
            "Not delivered: the session ended first. Queued to send again"
        } else {
            "Queued"
        };
        let cancel = self.can_withdraw || message.client_message_id.is_none();
        let model = self.model.clone();
        let cancel_id = format!("queued:{index}:cancel");
        let text = message
            .prompt_name
            .clone()
            .unwrap_or_else(|| message.text.clone());
        let body = self.plain(&format!("queued#{index}"), &text, cx);
        div()
            .flex()
            .flex_col()
            .items_end()
            .child(
                div()
                    .max_w(relative(0.85))
                    .min_w_0()
                    .rounded(zpx(8.))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .bg(t.panel_2.opacity(0.6))
                    .opacity(0.6)
                    .px(zpx(14.))
                    .py(zpx(10.))
                    .child(body)
                    .when(!message.attachments.is_empty(), |el| {
                        el.child(attachments(&message.attachments, cx))
                    }),
            )
            .child(
                div()
                    .mt(zpx(4.))
                    .flex()
                    .items_center()
                    .gap(zpx(4.))
                    .typed(Type::UiSm)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Queued, Size::Xs))
                    .child(state)
                    .when(cancel, |el| {
                        el.child(tracked(
                            cancel_id.clone(),
                            div()
                                .id(SharedString::from(cancel_id))
                                .relative()
                                .size(zpx(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(zpx(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.edge.opacity(0.6)))
                                .on_click(move |_, _, cx| {
                                    model.update(cx, |m, cx| m.cancel_queued(index, cx))
                                })
                                .child(icon(Key::Close, Size::Xs)),
                        ))
                    }),
            )
            .into_any_element()
    }
}

fn ready_card(card: &Card, workstream: &Workstream, cx: &App) -> AnyElement {
    match card.phase {
        ready::Phase::Review => review_card(card, workstream, cx),
    }
}

/// `ReviewCard`: the diff and notes the review holds, `Review changes` and Ship.
fn review_card(card: &Card, workstream: &Workstream, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let stat = |label: &'static str, value: String| {
        div()
            .flex()
            .items_baseline()
            .gap(zpx(6.))
            .child(div().text_color(t.ink_dim).child(label))
            .child(div().text_color(t.ink).child(value))
    };
    tracked(
        "ready",
        div()
            .relative()
            .max_w(zpx(520.))
            .flex()
            .flex_col()
            .gap(zpx(10.))
            .rounded(zpx(5.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .px(zpx(12.))
            .py(zpx(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .child(icon(Key::Review, Size::Sm).text_color(t.accent))
                    .child(
                        div()
                            .flex_1()
                            .typed(Type::Ui)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child("Ready for review"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(zpx(4.))
                            .typed(Type::Meta)
                            .tabular()
                            .child(
                                div()
                                    .text_color(t.diff_add)
                                    .child(format!("+{}", card.additions)),
                            )
                            .child(
                                div()
                                    .text_color(t.diff_del)
                                    .child(format!("−{}", card.deletions)),
                            ),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(2.))
                    .child(
                        div()
                            .truncate()
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child(card.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(fonts::MONO)
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(format!("{} → {}", card.branch, card.base)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(zpx(20.))
                    .typed(Type::Ui)
                    .child(stat("Files", format!("{} changed", card.files)))
                    .child(stat(
                        "Notes",
                        format!("{} · {} unresolved", card.notes, card.unresolved),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .child(tracked(
                        "ready-review",
                        sm(button(
                            "ready-review",
                            "Review changes",
                            Variant::Primary,
                            cx,
                        ))
                        .children(keymap::shown_chord("ws.review", cx).map(|chord| {
                            div()
                                .typed(Type::Meta)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .opacity(0.7)
                                .child(chord)
                        }))
                        .on_click({
                            let workstream = workstream.clone();
                            move |_, _, cx| {
                                review::request_open_at(&workstream, Default::default(), cx)
                            }
                        }),
                    ))
                    .children(changes::ship::ship_button(
                        "ready-ship",
                        &workstream.id,
                        Variant::Subtle,
                        cx,
                    )),
            ),
    )
    .into_any_element()
}

/// `gapForKinds`: space above a row by what it and the row before it are.
fn gap(prev: Option<&Row>, row: &Row) -> f32 {
    let quiet = |r: &Row| {
        matches!(
            r.body,
            Body::Tool(_) | Body::Thinking { .. } | Body::Group { .. } | Body::Subagent { .. }
        )
    };
    match prev {
        None => 0.,
        Some(_) if matches!(row.body, Body::User(_)) => 20.,
        Some(_) if matches!(row.body, Body::Assistant { .. }) => 16.,
        Some(p) if quiet(row) => {
            if quiet(p) {
                4.
            } else {
                8.
            }
        }
        Some(_) => 12.,
    }
}

/// `STEP_ROW`: a compact clickable step.
fn step(id: &str, cx: &App) -> gpui::Stateful<gpui::Div> {
    let edge = tokens(cx).edge;
    div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .items_center()
        .gap(zpx(8.))
        .min_h(zpx(26.))
        .px(zpx(6.))
        .rounded(zpx(4.))
        .cursor_pointer()
        .hover(move |s| s.bg(edge.opacity(0.4)))
}

fn step_static(cx: &App) -> gpui::Div {
    let _ = cx;
    div()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .min_h(zpx(26.))
        .px(zpx(6.))
        .typed(Type::Ui)
}

fn chevron(open: bool, cx: &App) -> impl IntoElement {
    let key = if open {
        Key::ChevronDown
    } else {
        Key::ChevronRight
    };
    div()
        .ml_auto()
        .flex_shrink_0()
        .text_color(tokens(cx).ink_dim)
        .child(icon(key, Size::Xs))
}

fn status_dot(status: Status, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let dot = |c: Hsla| {
        div()
            .flex_shrink_0()
            .size(zpx(8.))
            .rounded_full()
            .bg(c)
            .into_any_element()
    };
    match status {
        Status::Running => icon(Key::Loading, Size::Xs)
            .text_color(t.ink_dim)
            .into_any_element(),
        Status::Done => dot(t.ok),
        Status::Failed => dot(t.bad),
        Status::Pending => dot(t.ink_dim.opacity(0.5)),
    }
}

fn file_chip(path: &str, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .min_w_0()
        .truncate()
        .rounded(zpx(4.))
        .bg(t.edge.opacity(0.6))
        .px(zpx(6.))
        .py(zpx(2.))
        .typed(Type::Meta)
        .text_color(t.ink_dim)
        .child(base_name(path).to_string())
}

fn rule(color: Hsla) -> impl IntoElement {
    div().h(zpx(1.)).flex_1().bg(color)
}

fn boundary(label: &str, color: Hsla, cx: &App) -> AnyElement {
    let t = tokens(cx);
    div()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .typed(Type::Label)
        .text_color(color)
        .child(rule(t.edge))
        .child(label.to_uppercase())
        .child(rule(t.edge))
        .into_any_element()
}

fn notice(label: &str, bad: bool, cx: &App) -> gpui::Div {
    let t = tokens(cx);
    let (edge, bg, ink) = if bad {
        (t.bad.opacity(0.4), t.bad.opacity(0.08), t.bad_ink)
    } else {
        (t.line_strong, t.panel, t.ink_dim)
    };
    div()
        .flex()
        .flex_col()
        .gap(zpx(4.))
        .rounded(zpx(6.))
        .border_1()
        .border_color(edge)
        .bg(bg)
        .px(zpx(12.))
        .py(zpx(8.))
        .child(
            div()
                .text_center()
                .typed(Type::Ui)
                .text_color(ink)
                .child(label.to_string()),
        )
}

/// A remote server's attachment isn't on this disk; asked once per path, not per frame.
fn on_disk(path: &str) -> bool {
    thread_local! {
        static SEEN: std::cell::RefCell<std::collections::HashMap<String, bool>> = Default::default();
    }
    SEEN.with(|seen| {
        *seen
            .borrow_mut()
            .entry(path.to_string())
            .or_insert_with(|| std::path::Path::new(path).exists())
    })
}

pub fn attachments(list: &[Attachment], cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .flex()
        .flex_wrap()
        .gap(zpx(6.))
        .children(list.iter().map(move |a| {
            let local = on_disk(&a.path);
            let mut card = div()
                .flex()
                .flex_col()
                .gap(zpx(4.))
                .rounded(zpx(6.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .p(zpx(6.));
            if a.kind == AttachmentKind::Image && local {
                card = card.child(
                    img(std::path::PathBuf::from(&a.path))
                        .max_h(zpx(120.))
                        .max_w(zpx(200.)),
                );
            }
            card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(4.))
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Attachment, Size::Xs))
                    .child(a.name.clone()),
            )
        }))
}

fn held_placeholder(t: Tokens) -> impl IntoElement {
    let bar = |w: gpui::DefiniteLength, h: f32| {
        div()
            .h(zpx(h))
            .w(w)
            .rounded(zpx(3.))
            .bg(t.edge.opacity(0.6))
    };
    div()
        .mt(zpx(20.))
        .flex()
        .flex_col()
        .gap(zpx(6.))
        .child(bar(zpx(128.).into(), 12.))
        .child(bar(relative(0.6), 10.))
        .child(bar(relative(1.), 36.))
        .child(bar(relative(0.9), 10.))
}

impl Render for Transcript {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let older = self.built.start > 0;
        let (offset, max) = (self.scroll.offset().y, self.scroll.max_offset().y);
        if self.recheck {
            self.recheck = false;
            if f32::from(max + offset) < RESTICK {
                self.stuck = true;
            }
        }
        let rows = std::mem::take(&mut self.built.rows);
        let mut children: Vec<AnyElement> = Vec::with_capacity(rows.len() + 4);
        if older {
            children.push(
                tracked(
                    "transcript:older",
                    div()
                        .id("transcript:older")
                        .relative()
                        .mb(zpx(20.))
                        .flex()
                        .justify_center()
                        .child(
                            Button::new("transcript:older:button")
                                .label("Show earlier turns")
                                .small()
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| this.show_earlier(cx))),
                        ),
                )
                .into_any_element(),
            );
        }
        let lead = children.len();
        let divider = self.divider.clone();
        let card = self.ready.read(cx).card().cloned();
        let workstream = self.ready.read(cx).workstream().clone();
        let before = card.as_ref().and(self.ready_before.clone());
        for (i, row) in rows.iter().enumerate() {
            if let Some(card) = card
                .as_ref()
                .filter(|_| before.as_deref() == Some(row.id.as_str()))
            {
                children.push(
                    div()
                        .mt(zpx(16.))
                        .child(ready_card(card, &workstream, cx))
                        .into_any_element(),
                );
            }
            if let Some((at, device)) = divider.as_ref().filter(|(at, _)| *at == i) {
                let _ = at;
                children.push(
                    div()
                        .mt(zpx(if i > 0 { 20. } else { 0. }))
                        .child(boundary(&format!("New from {device}"), t.info, cx))
                        .into_any_element(),
                );
            }
            let element = self.row(row, cx);
            let tracker = format!("row:{}", row.id);
            children.push(
                tracked(
                    tracker,
                    div()
                        .relative()
                        .mt(zpx(gap(i.checked_sub(1).map(|p| &rows[p]), row)))
                        .child(element),
                )
                .into_any_element(),
            );
        }
        if let Some(anchor) = self.anchor.take() {
            if let Some(at) = rows.iter().position(|r| r.id == anchor) {
                let divided = usize::from(divider.as_ref().is_some_and(|(d, _)| *d <= at));
                self.scroll.scroll_to_top_of_item(lead + at + divided);
            }
        }
        if let Some(card) = card.as_ref().filter(|_| before.is_none()) {
            children.push(
                div()
                    .mt(zpx(16.))
                    .child(ready_card(card, &workstream, cx))
                    .into_any_element(),
            );
        }
        self.built.rows = rows;
        self.painted = self.built_at;
        if self.held {
            children.push(held_placeholder(t).into_any_element());
        }
        let queued = std::mem::take(&mut self.queued);
        for (i, message) in queued.iter().enumerate() {
            let chip = self.queued_chip(i, message, cx);
            children.push(div().mt(zpx(20.)).child(chip).into_any_element());
        }
        self.queued = queued;
        if self.stuck {
            self.scroll.scroll_to_bottom();
        }
        div()
            .id("transcript")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                let dy = e.delta.pixel_delta(gpui::px(16.)).y;
                if dy > gpui::px(0.) {
                    this.stuck = false;
                } else {
                    this.recheck = true;
                }
                cx.notify();
            }))
            .px(zpx(20.))
            .py(zpx(16.))
            .text_color(t.ink)
            .children(children)
    }
}
