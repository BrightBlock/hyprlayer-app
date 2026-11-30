//! An agent tab's composer before it has a session: `SessionChat`'s `handleStart`, whose first send
//! starts a `general` chat on the default harness.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, App, AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use gpui_component::{Disableable as _, Sizable as _};
use hyprlayer_client::client::RpcClient;
use hyprlayer_models::Stage;
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::{StreamRequest, StreamResponse, StreamStartOpts};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::connection::Connection;
use crate::features::goals::Launch;
use crate::io::Io;

pub struct Started(pub String);

impl EventEmitter<Started> for Start {}

pub struct Start {
    workstream: String,
    connection: Entity<Connection>,
    io: Io,
    input: Entity<TextareaState>,
    starting: bool,
    error: Option<String>,
    _input: Subscription,
}

impl Start {
    pub fn new(
        workstream: String,
        connection: Entity<Connection>,
        io: Io,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
                .placeholder("Message the agent")
        });
        let subscription = cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { shift: false, .. } => this.start(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        Self {
            workstream,
            connection,
            io,
            input,
            starting: false,
            error: None,
            _input: subscription,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        if text.is_empty() || self.starting {
            return;
        }
        let Some(client) = self.connection.read(cx).client() else {
            self.error = Some("Not connected".into());
            return cx.notify();
        };
        self.starting = true;
        self.error = None;
        let reply = self.io.spawn(start(client, self.workstream.clone(), text));
        cx.spawn(async move |this, cx| {
            let result = reply
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update(cx, |this, cx| {
                this.starting = false;
                match result {
                    Ok(session) => cx.emit(Started(session)),
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "unstarted": true,
            "starting": self.starting,
            "error": self.error,
            "composer": { "text": self.input.read(cx).value().to_string() },
        })
    }
}

async fn start(
    client: std::sync::Arc<RpcClient>,
    workstream_id: String,
    input: String,
) -> Result<String, WireError> {
    let settings = client.get_app_settings().await.ok();
    let launch = Launch::from_settings(settings.as_ref());
    let request = StreamRequest::StartStageSession {
        workstream_id,
        stage: Stage::General,
        input,
        attached_docs: Vec::new(),
        opts: StreamStartOpts {
            harness: Some(launch.harness),
            model: launch.model,
            effort: launch.effort,
            permission_mode: launch.permission,
            ..StreamStartOpts::default()
        },
        echo_user_messages: false,
        with_meta: false,
        all_partials: false,
    };
    let (response, stream_id, events) = client.open_session_stream(request).await?;
    let StreamResponse::StartStageSession { session, .. } = response else {
        let _ = client.cancel_stream(stream_id).await;
        return Err(WireError::protocol(
            "start_stage_session was answered with another command's response",
        ));
    };
    // The tab's own model attaches once the row is listed; this stream only carried the start.
    let launched = client.launch_and_converse(session.id.clone()).await;
    let _ = client.cancel_stream(stream_id).await;
    drop(events);
    launched?;
    Ok(session.id)
}

impl Render for Start {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let sendable = !self.starting && !self.text(cx).is_empty();
        let input = Textarea::new(&self.input)
            .appearance(false)
            .bordered(false)
            .disabled(self.starting);
        let composer = div()
            .flex()
            .flex_col()
            .px(px(20.))
            .pb(px(14.))
            .when_some(self.error.clone(), |el, e| {
                el.child(div().mb(px(6.)).typed(Type::Ui).text_color(t.bad).child(e))
            })
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(4.))
                    .pr(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .child(tracked(
                        "composer:input",
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .px(px(4.))
                            .py(px(2.))
                            .typed(Type::Body)
                            .child(input),
                    ))
                    .child(
                        div().pb(px(4.)).child(tracked(
                            "composer:send",
                            Button::new("composer:send")
                                .relative()
                                .icon(icon(Key::Send, Size::Md))
                                .primary()
                                .small()
                                .tooltip("Send")
                                .disabled(!sendable)
                                .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                        )),
                    ),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0())
            .child(composer)
    }
}
