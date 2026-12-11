//! An open session: its transcript over its composer, and a plan's preview beside them, which
//! Decision 4 accepts in place of the webview's inline preview.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, AnyView, App, AppContext as _, Context, Div, Entity, ExternalPaths,
    InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::Sizable as _;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_proto::WireError;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::markdown;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, Carry};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use std::rc::Rc;

use super::cards::{new_goal_card, new_ready, GoalCardEvent};
use super::composer::{Composer, ComposerEvent};
use super::drafts::Drafts;
use super::history;
use super::model::SessionModel;
use super::rows::Plan;
use super::transcript::{Transcript, TranscriptEvent};
use crate::connection::Connection;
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
    #[cfg(test)]
    preview_syncs: usize,
    carry: Carry,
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
        let ready = new_ready(
            model.clone(),
            row.workstream.clone(),
            connection.clone(),
            io.clone(),
            cx,
        );
        let weak_self = cx.weak_entity();
        let (goal, card_events) = match new_goal_card(
            row,
            Rc::new(move |event, window, cx| {
                let _ = weak_self.update(cx, |this, cx| {
                    if let GoalCardEvent::Reply(id) = event {
                        this.model.update(cx, |m, _| m.arm_resume(id.clone()));
                    }
                    this.composer.update(cx, |c, cx| c.focus(window, cx));
                });
            }),
            window,
            cx,
        ) {
            Some((goal, sub)) => (Some(goal), Some(sub)),
            None => (None, None),
        };
        let link = (connection.clone(), io.clone());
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
        composer.update(cx, |c, cx| c.set_session(&row.session, cx));
        let drawn = (!row.session.lead).then(|| row.session.workstream_id.clone());
        transcript.update(cx, |t, cx| t.set_drawer(drawn, cx));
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
                    ComposerEvent::ShowAsk(item) => this
                        .transcript
                        .update(cx, |t, cx| t.scroll_to_item(item, cx)),
                    ComposerEvent::Started(..)
                    | ComposerEvent::DismissNudge
                    | ComposerEvent::ClearAndResume
                    | ComposerEvent::Menu(_)
                    | ComposerEvent::Pick(_)
                    | ComposerEvent::Goal(_)
                    | ComposerEvent::Clear
                    | ComposerEvent::Library
                    | ComposerEvent::OpenDoc(_)
                    | ComposerEvent::DetachDoc(_)
                    | ComposerEvent::TurnEnded(_)
                    | ComposerEvent::Mode(_) => {}
                },
            ),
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
            #[cfg(test)]
            preview_syncs: 0,
            carry: Carry::default(),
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

    fn sync_preview(&mut self, text: &str, cx: &mut Context<Self>) {
        self.store.sync("preview", text, cx);
        #[cfg(test)]
        {
            self.preview_syncs += 1;
        }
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
            Some(text) => {
                self.sync_preview(text, cx);
                Shown::Text(text.clone())
            }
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
                let matches = this.preview.as_ref().is_some_and(|p| p.plan.key == wanted);
                if !matches {
                    return;
                }
                let shown = match doc {
                    Ok(doc) => {
                        this.sync_preview(&doc.content, cx);
                        Shown::Text(doc.content)
                    }
                    Err(e) => Shown::Failed(e.message),
                };
                if let Some(preview) = this.preview.as_mut() {
                    preview.shown = shown;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let chat = div()
            .relative()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            // Cached: a keystroke redraws the composer, not every mounted row.
            .children(
                self.carry.around(
                    AnyView::from(self.transcript.clone())
                        .cached(StyleRefinement::default().flex_1().min_h_0().w_full())
                        .into_any_element(),
                    {
                        let transcript = self.transcript.clone();
                        move |cx| transcript.read(cx).renders()
                    },
                ),
            )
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
                Shown::Text(text) => match self.store.get("preview") {
                    Some(state) => markdown::view(state, cx)
                        .mt(-markdown::lead(text))
                        .into_any_element(),
                    None => div().into_any_element(),
                },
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
                                    .icon(icon(Key::Close, Size::Xs).for_control(Size::Xs, window))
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
    chat.child(hyprlayer_ui::drop::zone(Key::Image, "Drop to attach", cx))
        .on_drop(move |dropped: &ExternalPaths, _, cx| {
            let paths = dropped.paths().to_vec();
            composer.update(cx, |c, cx| c.import(paths, cx));
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::{look, ThemeMode};
    use crate::config::Config;
    use crate::features::session::kept::Kept;
    use crate::features::session::model::Watch;
    use crate::features::session::store::tests::restored;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_models::{
        Harness, Session, SessionOrigin, SessionState, Stage, Workstream, WorkstreamStatus,
        WorktreeMode,
    };
    use hyprlayer_ui::theme;

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[gpui::test]
    fn preview_sync_runs_on_transition_not_every_render(cx: &mut gpui::TestAppContext) {
        let root = std::env::temp_dir().join(format!("hl-view-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.view".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let look = look(ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::keymap::bind(cx);
            theme::install(look.mode, look.tokens, cx);
        });

        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));
        let drafts = cx.new(|_| Drafts::load(&paths.config, io.clone()));
        let entry = restored(Vec::new(), false);
        let session_id = entry.id.clone();
        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let ws = Workstream {
            id: "ws-1".into(),
            project_path: "/repo".into(),
            title: "t".into(),
            slug: "t".into(),
            branch: "main".into(),
            worktree_path: "/repo".into(),
            base_branch: "main".into(),
            worktree_mode: WorktreeMode::Existing,
            stage: Stage::General,
            status: WorkstreamStatus::Active,
            parent_workstream_id: None,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: 0.,
            updated_at: 0.,
            archived_at: None,
        };
        let row = ActiveSession {
            session: Session {
                id: session_id,
                workstream_id: ws.id.clone(),
                stage: Stage::General,
                harness: Harness::Claude,
                provider_session_id: None,
                cwd: "/repo".into(),
                state: SessionState::Idle,
                model: None,
                cost_usd: None,
                started_at: 0.,
                ended_at: None,
                exit_summary: None,
                title: None,
                preview: None,
                archived_at: None,
                working: false,
                last_active_at: None,
                goal: None,
                origin: SessionOrigin::User,
                parent_session_id: None,
                effort: None,
                requested_permission_mode: None,
                permission_mode: None,
                lead: false,
            },
            workstream: ws,
            background_pending: false,
            glance: None,
        };

        let (view, vcx) = cx.add_window_view(|window, cx| {
            SessionView::new(&row, model, connection, io, drafts, None, window, cx)
        });
        vcx.run_until_parked();

        view.update(vcx, |v, cx| {
            v.preview(
                Plan {
                    tool_use_id: "tu-plan".into(),
                    key: "plans/demo.md".into(),
                    title: "Demo Plan".into(),
                    superseded: false,
                    text: Some("# Demo\n\nBody text.".into()),
                },
                cx,
            );
            assert_eq!(v.preview_syncs, 1);
            assert!(v.store.get("preview").is_some());
        });

        // Multiple renders must not re-sync or mutate the preview TextViewState.
        for _ in 0..3 {
            view.update(vcx, |_, cx| cx.notify());
            vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        }

        view.read_with(vcx, |v, cx| {
            assert_eq!(v.preview_syncs, 1);
            let rendered = v
                .store
                .get("preview")
                .expect("preview synced")
                .read(cx)
                .rendered_text()
                .as_str()
                .trim_end()
                .to_string();
            assert!(rendered.contains("Body text."));
        });
    }
}
