//! An open session: its transcript over its composer, and a plan's preview beside them, which
//! Decision 4 accepts in place of the webview's inline preview.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, App, AppContext as _, Context, Div, Entity, ExternalPaths,
    InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::Sizable as _;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_proto::WireError;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::markdown;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::composer::{Composer, ComposerEvent};
use super::drafts::Drafts;
use super::history;
use super::model::SessionModel;
use super::ready::Ready;
use super::rows::Plan;
use super::transcript::{Transcript, TranscriptEvent};
use crate::connection::Connection;
use crate::features::review::handoff::{GoalCard, GoalCardEvent};
use crate::features::review::Review;
use crate::io::Io;

enum Shown {
    Loading,
    Text(String),
    Failed(String),
}

struct Preview {
    plan: Plan,
    shown: Shown,
}

pub struct SessionView {
    model: Entity<SessionModel>,
    pub transcript: Entity<Transcript>,
    pub composer: Entity<Composer>,
    connection: Entity<Connection>,
    io: Io,
    preview: Option<Preview>,
    store: markdown::Store,
    _subscriptions: Vec<Subscription>,
}

impl SessionView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        row: &ActiveSession,
        model: Entity<SessionModel>,
        connection: Entity<Connection>,
        io: Io,
        drafts: Entity<Drafts>,
        composer: Option<Entity<Composer>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        super::live::register(&row.session.id, &model, cx);
        let cwd = row.workstream.worktree_path.clone();
        let ready = cx.new(|cx| {
            Ready::new(
                model.clone(),
                row.workstream.clone(),
                connection.clone(),
                io.clone(),
                cx,
            )
        });
        let goal = cx
            .try_global::<Review>()
            .cloned()
            .map(|review| cx.new(|cx| GoalCard::new(review, row, cx)));
        let link = (connection.clone(), io.clone());
        let card_events = goal.as_ref().map(|goal| {
            cx.subscribe_in(
                goal,
                window,
                |this, _, event: &GoalCardEvent, window, cx| {
                    if let GoalCardEvent::Reply(id) = event {
                        this.model.update(cx, |m, _| m.arm_resume(id.clone()));
                    }
                    this.composer.update(cx, |c, cx| c.focus(window, cx));
                },
            )
        });
        let transcript = cx.new(|cx| Transcript::new(model.clone(), ready, goal, cwd, link, cx));
        let (stage, id) = (row.session.stage, row.session.id.clone());
        let composer = match composer {
            Some(composer) => {
                composer.update(cx, |c, cx| c.attach(model.clone(), stage, window, cx));
                composer
            }
            None => cx.new(|cx| {
                let ws = row.workstream.clone();
                let (c, io) = (connection.clone(), io.clone());
                Composer::new(
                    Some(model.clone()),
                    stage,
                    &id,
                    ws,
                    c,
                    io,
                    drafts,
                    window,
                    cx,
                )
            }),
        };
        composer.update(cx, |c, _| c.set_harness(row.session.harness));
        let mut subscriptions = vec![
            cx.subscribe(
                &transcript,
                |this, _, event: &TranscriptEvent, cx| match event {
                    TranscriptEvent::Preview(plan) => this.preview(plan.clone(), cx),
                    TranscriptEvent::OpenSettings(_) | TranscriptEvent::OpenSender(_) => {}
                },
            ),
            cx.subscribe(
                &composer,
                |this, _, event: &ComposerEvent, cx| match event {
                    ComposerEvent::Sent => {
                        this.transcript.update(cx, |t, cx| t.scroll_to_bottom(cx))
                    }
                    ComposerEvent::JumpTo(tool) => this
                        .transcript
                        .update(cx, |t, cx| t.scroll_to_tool(tool, cx)),
                    ComposerEvent::Started(_)
                    | ComposerEvent::DismissNudge
                    | ComposerEvent::ClearAndResume
                    | ComposerEvent::Goal(_)
                    | ComposerEvent::Clear
                    | ComposerEvent::Library
                    | ComposerEvent::OpenDoc(_)
                    | ComposerEvent::DetachDoc(_)
                    | ComposerEvent::TurnEnded(_)
                    | ComposerEvent::Mode(_) => {}
                },
            ),
            cx.observe(&model, |_, _, cx| cx.notify()),
        ];
        subscriptions.extend(card_events);
        Self {
            model,
            transcript,
            composer,
            connection,
            io,
            preview: None,
            store: markdown::Store::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn model(&self) -> &Entity<SessionModel> {
        &self.model
    }

    pub fn goal_source(
        &self,
        cx: &gpui::App,
    ) -> Option<Entity<crate::features::goals::session_goal::SessionGoal>> {
        self.transcript.read(cx).goal_source(cx)
    }

    /// A Goal view timeline row: the transcript shows that iteration's divider.
    pub fn jump_to_message(&mut self, client_message_id: &str, cx: &mut Context<Self>) {
        self.transcript
            .update(cx, |t, cx| t.jump_to_message(client_message_id, cx));
    }

    /// The model's dump, plus what the view rendered from it.
    pub fn dump(&self, cx: &gpui::App) -> Value {
        let mut dump = self.model.read(cx).dump();
        let transcript = self.transcript.read(cx).dump(cx);
        if let (Some(dump), Value::Object(rendered)) = (dump.as_object_mut(), transcript) {
            dump.extend(rendered);
            dump.insert("composer".into(), self.composer.read(cx).dump(cx));
            dump.insert(
                "preview".into(),
                json!(self.preview.as_ref().map(|p| json!({
                    "toolUseId": p.plan.tool_use_id,
                    "key": p.plan.key,
                    "loaded": matches!(p.shown, Shown::Text(_)),
                }))),
            );
        }
        dump
    }

    /// The plan card whose preview shows marks itself active.
    fn previewing(&mut self, cx: &mut Context<Self>) {
        let shown = self.preview.as_ref().map(|p| p.plan.tool_use_id.clone());
        self.transcript
            .update(cx, |t, cx| t.set_previewing(shown, cx));
        cx.notify();
    }

    fn preview(&mut self, plan: Plan, cx: &mut Context<Self>) {
        if self
            .preview
            .as_ref()
            .is_some_and(|p| p.plan.tool_use_id == plan.tool_use_id)
        {
            self.preview = None;
            self.previewing(cx);
            return;
        }
        let shown = match &plan.text {
            Some(text) => Shown::Text(text.clone()),
            None => {
                self.load(plan.key.clone(), cx);
                Shown::Loading
            }
        };
        self.preview = Some(Preview { plan, shown });
        self.previewing(cx);
    }

    fn load(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let wanted = key.clone();
        let doc = self.io.spawn(async move { client.get_doc(key).await });
        cx.spawn(async move |this, cx| {
            let doc = doc
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update(cx, |this, cx| {
                let Some(preview) = this.preview.as_mut().filter(|p| p.plan.key == wanted) else {
                    return;
                };
                preview.shown = match doc {
                    Ok(doc) => Shown::Text(doc.content),
                    Err(e) => Shown::Failed(e.message),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SessionView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let chat = div()
            .relative()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(self.transcript.clone())
            .child(self.composer.clone())
            // `PromptHistoryStack`, over the chat's top right corner.
            .children(history::stack(&self.composer, cx));
        let chat = droppable(chat, self.composer.clone(), cx);
        let pane = self.preview.as_ref().map(|p| {
            let body = match &p.shown {
                Shown::Loading => div()
                    .text_color(t.ink_dim)
                    .child("Loading the plan…")
                    .into_any_element(),
                Shown::Failed(e) => div().text_color(t.bad).child(e.clone()).into_any_element(),
                Shown::Text(text) => {
                    let state = self.store.sync("preview", text, cx);
                    markdown::view(&state, cx)
                        .mt(-markdown::lead(text))
                        .into_any_element()
                }
            };
            tracked(
                "preview",
                div()
                    .relative()
                    .w(relative(0.45))
                    .flex()
                    .flex_col()
                    .border_l_1()
                    .border_color(t.edge)
                    .child(
                        div()
                            .h(zpx(28.))
                            .px(zpx(12.))
                            .flex()
                            .items_center()
                            .gap(zpx(8.))
                            .border_b_1()
                            .border_color(t.edge)
                            .typed(Type::Ui)
                            .child(icon(Key::Doc, Size::Xs).text_color(t.ink_dim))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(p.plan.title.clone()),
                            )
                            .child(tracked(
                                "preview:close",
                                Button::new("preview:close")
                                    .relative()
                                    .icon(icon(Key::Close, Size::Xs))
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.preview = None;
                                        this.previewing(cx);
                                    })),
                            )),
                    )
                    .child(
                        div()
                            .id("preview:body")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p(zpx(16.))
                            .child(body),
                    ),
            )
        });
        div()
            .size_full()
            .flex()
            .child(chat)
            .when_some(pane, |el, pane| el.child(pane))
    }
}

/// `SessionChat`'s drop target: files from the OS attach through the composer.
pub(super) fn droppable(chat: Div, composer: Entity<Composer>, cx: &App) -> Div {
    chat.child(drop_zone(cx))
        .on_drop(move |dropped: &ExternalPaths, _, cx| {
            let paths = dropped.paths().to_vec();
            composer.update(cx, |c, cx| c.import(paths, cx));
        })
}

/// Painted only while files from the OS are over the chat.
fn drop_zone(cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .absolute()
        .inset_0()
        .p(zpx(8.))
        .invisible()
        .drag_over::<ExternalPaths>(|s, _, _, _| s.visible())
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(12.))
                .border_2()
                .border_dashed()
                .border_color(t.accent)
                .bg(t.accent.opacity(0.1))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.))
                        .rounded(zpx(8.))
                        .bg(t.panel)
                        .px(zpx(14.))
                        .py(zpx(8.))
                        .shadow_lg()
                        .typed(Type::Body)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(icon(Key::Image, Size::Sm))
                        .child("Drop to attach"),
                ),
        )
}
