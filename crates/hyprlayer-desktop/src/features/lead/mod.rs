//! The Lead on the board: `LeadChip`, the dock (`LeadDock`, `LeadSplit`) and its ask bar, and the
//! Lead panel (`LeadPanel`) beside the expanded dock's chat.

pub mod dock;
pub mod harness;
pub mod meters;
pub mod panel;
pub mod phase;
pub mod state;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, Focusable as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity,
    Window,
};
use hyprlayer_models::{LeadQueueItem, LeadQueueState};
use hyprlayer_ui::button::{web_button_state, Look, Scale};
use hyprlayer_ui::fonts;
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

pub use dock::{LeadDock, LeadDockOverlay, LeadDockProps, LeadDockView, LeadPanelView};

use crate::navigation::Navigation;

/// The dock's ask field, kept across renders.
pub struct LeadAsk {
    pub input: Entity<InputState>,
    pub sending: bool,
    dock: WeakEntity<LeadDockView>,
    project: String,
    _input: Subscription,
}

impl LeadAsk {
    pub fn new(
        dock: WeakEntity<LeadDockView>,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Ask the Lead to start, check or land work…")
        });
        let typed =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            );
        Self {
            input,
            sending: false,
            dock,
            project,
            _input: typed,
        }
    }

    fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.draft(cx);
        if text.is_empty() || self.sending {
            return;
        }
        self.sending = true;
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
            Look::Primary,
            Scale::Sm,
            sending,
            empty,
            cx,
        )
        .when(!sending && !empty, |el| {
            el.on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
        });
        div()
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
            .child(tracked("lead-ask-send", send))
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
        let ask = match &self.lead_ask {
            Some((p, ask)) if p == project => ask.clone(),
            _ => {
                let (dock, path) = (cx.weak_entity(), project.to_string());
                let ask = cx.new(|cx| LeadAsk::new(dock, path.clone(), window, cx));
                self.lead_ask = Some((path, ask.clone()));
                ask
            }
        };
        let input = ask.read(cx).input.clone();
        input.update(cx, |i, cx| i.set_value(text.to_string(), window, cx));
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
        self.services.call_in(
            move |c| async move { c.message_lead(project, text).await },
            move |this: &mut Self, result, window, cx| {
                let sent = result.is_ok();
                if sent {
                    let _ = this.nav.update(cx, |_, cx| {
                        cx.emit(crate::navigation::NavEvent::LeadMessaged(path.clone()))
                    });
                }
                let _ = ask.update(cx, |a, cx| {
                    a.sending = false;
                    if sent {
                        a.input.update(cx, |i, cx| i.set_value("", window, cx));
                    }
                    cx.notify();
                });
                match result {
                    Ok(_) => {
                        let ws = this.lead_for(&path, cx).and_then(|l| l.workstream_id);
                        this.dock.clear_note(ws.as_deref());
                        this.dock.expand_on_send = Some(path);
                        cx.notify();
                    }
                    Err(e) => {
                        let _ = this.nav.update(cx, |n, cx| n.fail(&e, cx));
                    }
                }
            },
            window,
            cx,
        );
    }

    pub fn reorder_lead_queue(
        &mut self,
        project: &str,
        ids: Vec<String>,
        cx: &mut Context<Self>,
    ) {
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
        let ask = self
            .lead_ask
            .as_ref()
            .filter(|(p, _)| p == project)
            .map(|(_, a)| a.read(cx));
        let note = self.dock.note(lead.workstream_id.as_deref());
        json!({
            "ask": ask.map(|a| a.input.read(cx).value().to_string()),
            "sending": ask.is_some_and(|a| a.sending),
            "workstream": lead.workstream_id,
            "session": lead.session_id,
            "driving": lead.driving,
            "panel": !self.props.lead_panel_hidden,
            "queue": self.queued(project, cx).map(|q| q.iter().map(|i| i.id.clone()).collect::<Vec<_>>()),
            "dock": self.dock.phase.name(),
            "reply": self.lead_reply(cx),
            "chat": self.chat_dump(cx),
            "busy": self.lead_model(cx).and_then(|m| {
                m.read(cx).entry().map(|e| crate::features::session::store::is_busy(&e.view))
            }),
            "question": self.question_dump(cx),
            "note": note.map(|n| json!({ "title": n.title, "body": n.body })),
            "width": self.props.lead_state.width,
            "running": self.driving(project, &lead, cx).iter().map(|w| w.item.id.clone()).collect::<Vec<_>>(),
            "host": self.host_dump(cx),
            "remoteControl": lead.remote_control,
            "remoteUrl": lead.remote_control_url,
            "harness": lead.harness.as_str(),
        })
    }
}

impl Navigation {
    /// "Lead" or "Lead · driving N of M", M counting every workstream but the Lead's own.
    pub fn render_lead_chip(&self, project: &str, cx: &App) -> Option<AnyElement> {
        let lead = self.lead_for(project, cx)?;
        let t = tokens(cx);
        let total = self
            .workstreams
            .read(cx)
            .last()
            .map(|l| {
                l.iter()
                    .filter(|w| {
                        w.item.project_path == project
                            && Some(&w.item.id) != lead.workstream_id.as_ref()
                    })
                    .count()
            })
            .unwrap_or_default();
        let label = if lead.driving.is_empty() {
            "Lead".to_string()
        } else {
            format!("Lead · driving {} of {total}", lead.driving.len())
        };
        Some(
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
                    .font_family(fonts::MONO)
                    .typed(Type::Meta)
                    .text_color(t.ink_2)
                    .child(dock::lead_mark(16.0, t))
                    .child(label),
            )
            .into_any_element(),
        )
    }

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

    pub fn lead_dump(&self, cx: &App) -> Value {
        self.lead_dock
            .read(cx)
            .dump(self.route.project_path(), cx)
    }
}
