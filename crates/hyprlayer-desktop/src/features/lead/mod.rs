//! The Lead on the board: `LeadChip`, the dock (`LeadDock`, `LeadSplit`) and its ask bar, and the
//! Lead panel (`LeadPanel`) beside the expanded dock's chat.

pub(crate) mod chat;
pub(crate) mod dock;
pub(crate) mod harness;
mod kept;
pub(crate) mod meters;
mod panel;
pub(crate) mod phase;
pub(crate) mod reviews;
pub(crate) mod threads;
pub use crate::state::lead as state;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity,
    Window, div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::SessionEvent;
use hyprlayer_models::{LeadQueueItem, LeadQueueState, LeadSend, LeadView};
use hyprlayer_ui::button::{Look, Scale, web_button_state};
use hyprlayer_ui::fonts;
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

pub use dock::{LeadDockOverlay, LeadDockProps, LeadDockView};

use crate::features::session::composer::{LEAD_HINT, LEAD_OFF};
use crate::features::session::drafts::{self, SavedDrafts};
use crate::features::session::lead_sign_in;
use crate::navigation::{Navigation, SignIns};
use crate::services::Services;

pub(crate) async fn confirm_lead_message_stored(
    client: &RpcClient,
    project_path: &str,
    client_message_id: &str,
) -> Option<(String, String)> {
    let lead = client
        .list_leads()
        .await
        .ok()?
        .into_iter()
        .find(|l| l.project_path == project_path)?;
    let (workstream_id, session_id) = (lead.workstream_id?, lead.session_id?);
    let log = client.get_session_log(session_id.clone()).await.ok()?;
    let stored = log.iter().any(|entry| {
        matches!(
            &entry.event,
            SessionEvent::UserMessage {
                client_message_id: Some(id),
                ..
            } if id == client_message_id
        )
    });
    stored.then_some((workstream_id, session_id))
}

/// The dock's ask field, kept across renders.
pub struct LeadAsk {
    pub input: Entity<InputState>,
    pub sending: bool,
    /// The last send's failure, shown over the kept draft until the next edit or send.
    pub error: Option<crate::error::UiError>,
    dock: WeakEntity<LeadDockView>,
    target: String,
    project: String,
    draft_key: String,
    _input: Subscription,
    _signed_in: Subscription,
    _lead_on: Subscription,
}

impl LeadAsk {
    pub fn new(
        dock: WeakEntity<LeadDockView>,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let target = cx.global::<Services>().connection.read(cx).target().name();
        let draft_key = drafts::key(&target, &format!("ask:{project}"));
        let kept = (cx.try_global::<SavedDrafts>())
            .map(|d| d.0.read(cx).get(&draft_key).to_string())
            .unwrap_or_default();
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx)
                .placeholder(LEAD_HINT)
                .default_value(kept.clone());
            input.set_selected_range(kept.len()..kept.len(), cx);
            input
        });
        let typed =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    InputEvent::Change => {
                        this.keep(cx);
                        let empty = this.draft(cx).is_empty();
                        this.error =
                            (this.error.take()).filter(|e| !empty && lead_sign_in::needed(e));
                        cx.notify()
                    }
                    _ => {}
                },
            );
        let signed_in = cx.observe_global_in::<SignIns>(window, |this, window, cx| {
            let on_same_server =
                cx.global::<Services>().connection.read(cx).target().name() == this.target;
            if on_same_server
                && lead_sign_in::landed_on(&this.target, cx)
                && this.error.as_ref().is_some_and(lead_sign_in::needed)
            {
                this.submit(window, cx);
            }
        });
        let settings = cx.global::<Services>().settings.clone();
        let lead_on = cx.observe(&settings, |this, settings, cx| {
            if settings
                .read(cx)
                .view()
                .is_some_and(|s| s.agent_control.lead().enabled)
            {
                this.error.take_if(|e| e.code == LEAD_OFF);
                cx.notify();
            }
        });
        Self {
            input,
            sending: false,
            error: None,
            dock,
            target,
            project,
            draft_key,
            _input: typed,
            _signed_in: signed_in,
            _lead_on: lead_on,
        }
    }

    fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    fn keep(&self, cx: &mut App) {
        let text = self.input.read(cx).value().to_string();
        if let Some(drafts) = cx.try_global::<SavedDrafts>().map(|d| d.0.clone()) {
            drafts.update(cx, |d, _| d.set(&self.draft_key, &text));
        }
    }

    fn set_text(&self, text: &str, window: &mut Window, cx: &mut App) {
        (self.input).update(cx, |i, cx| i.set_value(text.to_string(), window, cx));
        self.keep(cx);
    }

    pub(super) fn take(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let text = self.input.read(cx).value().to_string();
        if self.sending || text.trim().is_empty() {
            return None;
        }
        self.set_text("", window, cx);
        self.error = None;
        cx.notify();
        Some(text)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.draft(cx);
        if text.is_empty() || self.sending {
            return;
        }
        self.sending = true;
        self.error = None;
        cx.notify();
        let (dock, project, ask) = (self.dock.clone(), self.project.clone(), cx.weak_entity());
        // Deferred: with no client, `call` answers at once and updates this entity.
        window.defer(cx, move |window, cx| {
            let _ = dock.update(cx, |d, cx| d.message_lead(project, text, ask, window, cx));
        });
    }
}

impl gpui::Render for LeadAsk {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (sending, empty) = (self.sending, self.draft(cx).is_empty());
        let send = web_button_state(
            "lead-ask-send",
            "Send",
            Look::Accent,
            Scale::Sm,
            sending,
            empty,
            cx,
        )
        .when(!sending && !empty, |el| {
            el.on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
        });
        let error = self.error.as_ref().map(|e| {
            if lead_sign_in::needed(e) {
                let retry = cx.listener(|this, _, window, cx| this.submit(window, cx));
                let services = cx.global::<Services>();
                return div().py(zpx(6.0)).child(lead_sign_in::card(
                    "lead-ask-sign-in",
                    Box::new(retry),
                    &services.connection,
                    &services.io,
                    cx,
                ));
            }
            let dismiss: hyprlayer_ui::button::OnClick = Box::new(cx.listener(|this, _, _, cx| {
                this.error = None;
                cx.notify();
            }));
            div()
                .pt(zpx(6.0))
                .pr(zpx(10.0))
                .pl(zpx(4.0))
                .child(crate::error::error_note_raw(
                    "lead-ask-error",
                    e,
                    Some(dismiss),
                    cx,
                ))
        });
        let row = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .py(zpx(6.0))
            .pr(zpx(10.0))
            .pl(zpx(4.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(zpx(28.0))
                    .flex()
                    .items_center()
                    .child(
                        Input::new(&self.input)
                            .appearance(false)
                            .placeholder_alpha(1.0)
                            .typed(Type::Body)
                            .px(zpx(0.0)),
                    ),
            )
            .child(tracked("lead-ask-send", send));
        div().flex().flex_col().children(error).child(row)
    }
}

impl LeadDockView {
    pub(super) fn queued(&self, project: &str, cx: &App) -> Option<Vec<LeadQueueItem>> {
        let (path, queue, _) = self.lead_queue.as_ref()?;
        if path != project {
            return None;
        }
        let mut items: Vec<LeadQueueItem> = queue
            .read(cx)
            .last()?
            .iter()
            .filter(|i| i.state == LeadQueueState::Queued)
            .cloned()
            .collect();
        items.sort_by_key(|i| i.position);
        Some(items)
    }

    /// `offerLeadDraft`: puts `text` in the project's ask field and focuses it.
    pub fn offer_lead_draft(
        &mut self,
        project: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ask = self.ensure_lead_ask(project, window, cx);
        let input = ask.read(cx).input.clone();
        ask.update(cx, |a, cx| a.set_text(text, window, cx));
        input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub fn message_lead(
        &mut self,
        project: String,
        text: String,
        ask: WeakEntity<LeadAsk>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = project.clone();
        let sent_text = text.clone();
        let nonce = uuid::Uuid::new_v4().to_string();
        self.services.call_in(
            move |c| async move {
                if c.server_features().lead_clear {
                    let send = LeadSend {
                        text,
                        docs: Vec::new(),
                        prompt_name: None,
                        client_message_id: Some(nonce.clone()),
                        launch: None,
                    };
                    // server-compat: gated on lead_clear
                    match c.send_to_lead(project.clone(), send).await {
                        Ok(id) => Ok(id),
                        Err(err) => match confirm_lead_message_stored(&c, &project, &nonce).await {
                            Some((_, id)) => Ok(id),
                            None => Err(err),
                        },
                    }
                } else {
                    c.message_lead(project, text).await
                }
            },
            move |this: &mut Self, result, window, cx| {
                let sent = result.is_ok();
                if sent {
                    let _ = this.nav.update(cx, |_, cx| {
                        cx.emit(crate::navigation::NavEvent::LeadMessaged(path.clone()))
                    });
                }
                let _ = ask.update(cx, |a, cx| {
                    a.sending = false;
                    match &result {
                        Ok(_) => {
                            if a.draft(cx) == sent_text {
                                a.set_text("", window, cx);
                            }
                            a.error = None;
                        }
                        Err(e) => a.error = Some(e.clone()),
                    }
                    cx.notify();
                });
                let shown = this.shown_ask(cx).map(|a| a.entity_id());
                if let Err(e) = &result
                    && shown != Some(ask.entity_id())
                {
                    let _ = this.nav.update(cx, |n, cx| n.fail(e, cx));
                }
                if sent {
                    let ws = this.lead_for(&path, cx).and_then(|l| l.workstream_id);
                    this.dock.clear_note(ws.as_deref());
                    if this.props.project.as_deref() == Some(path.as_str()) {
                        this.dock.expand_on_send = Some(path);
                    }
                    this.sync_lead_state(window, cx);
                    cx.notify();
                }
            },
            window,
            cx,
        );
    }

    pub fn reorder_lead_queue(&mut self, project: &str, ids: Vec<String>, cx: &mut Context<Self>) {
        let project = project.to_string();
        self.services.call(
            move |c| async move { c.reorder_lead_queue(project, ids).await },
            |this: &mut Self, result, cx| {
                if let Err(e) = result {
                    let _ = this.nav.update(cx, |n, cx| n.fail(&e, cx));
                }
            },
            cx,
        );
    }

    pub fn remove_lead_item(&mut self, project: &str, id: &str, cx: &mut Context<Self>) {
        let (project, id) = (project.to_string(), id.to_string());
        self.services.call(
            move |c| async move { c.remove_lead_queue_item(project, id).await },
            |this: &mut Self, result, cx| {
                if let Err(e) = result {
                    let _ = this.nav.update(cx, |n, cx| n.fail(&e, cx));
                }
            },
            cx,
        );
    }

    pub fn dump(&self, project: Option<&str>, cx: &App) -> Value {
        let Some(project) = project else {
            return Value::Null;
        };
        let Some(lead) = self.lead_for(project, cx) else {
            return Value::Null;
        };
        let ask = self.ask_for(project, cx);
        let ask = ask.as_ref().map(|a| a.read(cx));
        let note = self.dock.note(lead.workstream_id.as_deref());
        let chat = self.panel_dump(cx).unwrap_or(Value::Null);
        let sessions = self
            .services
            .sessions
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let ptys = self
            .services
            .ptys
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let driving = self.driving(project, &lead, cx);
        let running_steps: serde_json::Map<String, Value> = driving
            .iter()
            .map(|w| {
                (
                    w.item.id.clone(),
                    json!(panel::running_step(&lead, w, &sessions, &ptys)),
                )
            })
            .collect();
        let (remote_on, remote_url) = match harness::remote_control_dock(&lead) {
            harness::RemoteControlDock::Toggle {
                on,
                url,
                supported: true,
            } => (on, url),
            _ => (false, None),
        };
        json!({
            "ask": ask.map(|a| a.input.read(cx).value().to_string()),
            "sending": ask.is_some_and(|a| a.sending),
            "error": ask.and_then(|a| a.error.as_ref()).map(|e| json!({ "code": e.code, "message": e.message, "remedy": e.remedy })),
            "workstream": lead.workstream_id,
            "session": lead.session_id,
            "driving": lead.driving,
            "panel": !self.props.lead_panel_hidden,
            "queue": self.queued(project, cx).map(|q| q.iter().map(|i| i.id.clone()).collect::<Vec<_>>()),
            "dock": self.dock.phase.name(),
            "reply": self.shown_reply(cx),
            "header": self.header_text(&lead, self.dock.mounted(), cx),
            "chat": chat["rows"],
            "drawer": chat["composer"]["drawer"],
            "composer": chat["composer"]["text"],
            "hint": chat["composer"]["hint"],
            "view": chat,
            "busy": self.lead_model(cx).and_then(|m| {
                m.read(cx).entry().map(|e| crate::features::session::store::is_busy(&e.view))
            }),
            "question": self.question_dump(cx),
            "note": note.map(|n| json!({ "title": n.title, "body": n.body })),
            "width": self.props.lead_state.width,
            "running": driving.iter().map(|w| w.item.id.clone()).collect::<Vec<_>>(),
            "runningSteps": running_steps,
            "host": self.host_dump(cx),
            "remoteControl": remote_on,
            "remoteUrl": remote_url,
            "harness": lead.harness.as_str(),
            "withOthers": self.threads.read(cx).dump(project, cx),
            "collapsedSections": self.props.lead_state.collapsed_sections,
        })
    }
}

/// The Lead for `project`, from the shared `leads` query.
pub(crate) fn lead_for(
    leads: &Entity<crate::query::Query<(), Vec<LeadView>>>,
    project: &str,
    cx: &App,
) -> Option<LeadView> {
    leads
        .read(cx)
        .last()?
        .iter()
        .find(|l| l.project_path == project)
        .cloned()
}

/// "Lead" or "Lead · driving N of M", M counting every workstream but the Lead's own.
pub(crate) fn render_lead_chip(
    lead: &hyprlayer_models::LeadView,
    total: usize,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let label = if lead.driving.is_empty() {
        "Lead".to_string()
    } else {
        format!("Lead · driving {} of {total}", lead.driving.len())
    };
    tracked(
        "lead-chip",
        div()
            .relative()
            .flex()
            .items_center()
            .flex_none()
            .gap(zpx(6.0))
            .px(zpx(8.0))
            .h(zpx(24.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.line_strong)
            .font_family(fonts::mono().family)
            .typed(Type::Meta)
            .text_color(t.ink_2)
            .child(dock::lead_mark(16.0, t))
            .child(label),
    )
    .into_any_element()
}

impl Navigation {
    pub fn offer_lead_draft(
        &mut self,
        project: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lead_dock
            .update(cx, |d, cx| d.offer_lead_draft(project, text, window, cx));
    }

    pub fn reorder_lead_queue(
        &mut self,
        project: &str,
        ids: Vec<String>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lead_dock
            .update(cx, |d, cx| d.reorder_lead_queue(project, ids, cx));
    }

    pub fn lead_dump(&self, cx: &App) -> Value {
        self.lead_dock.read(cx).dump(self.route.project_path(), cx)
    }
}
