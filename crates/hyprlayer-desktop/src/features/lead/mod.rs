//! The Lead on the board: `LeadChip`, the queue (`LeadPanel`/`LeadQueue`) and the dock's ask bar.

use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use hyprlayer_models::{LeadQueueItem, LeadQueueState};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::navigation::Navigation;

/// The dock's ask field, kept across renders.
pub struct LeadAsk {
    pub input: Entity<InputState>,
    pub sending: bool,
    _sent: Subscription,
}

impl LeadAsk {
    pub fn new(
        nav: gpui::WeakEntity<Navigation>,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Ask the Lead to start, check or land work…")
        });
        let sent = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::PressEnter { .. }) || this.sending {
                    return;
                }
                let text = input.read(cx).value().trim().to_string();
                if text.is_empty() {
                    return;
                }
                this.sending = true;
                let (nav, project, ask) = (nav.clone(), project.clone(), cx.weak_entity());
                // Deferred: with no client, `rpc` answers at once and updates this entity.
                window.defer(cx, move |window, cx| {
                    let _ = nav.update(cx, |n, cx| n.message_lead(project, text, ask, window, cx));
                });
            },
        );
        Self {
            input,
            sending: false,
            _sent: sent,
        }
    }
}

impl gpui::Render for LeadAsk {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex_1()
            .child(Input::new(&self.input).typed(Type::Body))
    }
}

impl Navigation {
    fn queued(&self, project: &str, cx: &App) -> Option<Vec<LeadQueueItem>> {
        let (path, queue) = self.lead_queue.as_ref()?;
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
                    .gap(zpx(4.0))
                    .px(zpx(6.0))
                    .h(zpx(22.0))
                    .rounded(zpx(3.0))
                    .border_1()
                    .border_color(t.edge)
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Lead, Size::Xs))
                    .child(label),
            )
            .into_any_element(),
        )
    }

    pub fn render_lead_panel(
        &mut self,
        project: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.lead_for(project, cx)?;
        if self.state.lead_panel_hidden {
            return None;
        }
        let t = tokens(cx);
        let items = self.queued(project, cx).unwrap_or_default();
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        let mut list = div().flex().flex_col().gap(zpx(4.0));
        if items.is_empty() {
            list = list.child(
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_4)
                    .child("Nothing queued"),
            );
        }
        for (at, item) in items.iter().enumerate() {
            let key = format!("lead-queue:{}", item.id);
            let mover = |delta: isize, key_icon: Key, id: &str, cx: &mut Context<Self>| {
                let (ids, project) = (ids.clone(), project.to_string());
                div()
                    .id(SharedString::from(format!("lead-move:{id}:{delta}")))
                    .text_color(t.ink_4)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let to = at as isize + delta;
                        if to < 0 || to as usize >= ids.len() {
                            return;
                        }
                        let mut order = ids.clone();
                        order.swap(at, to as usize);
                        this.reorder_lead_queue(&project, order, window, cx);
                    }))
                    .child(icon(key_icon, Size::Xs))
            };
            let (remove_id, project_path) = (item.id.clone(), project.to_string());
            list = list.child(tracked(
                key.clone(),
                div()
                    .id(SharedString::from(key))
                    .relative()
                    .p(zpx(8.0))
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .flex()
                    .gap(zpx(6.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(mover(-1, Key::ArrowUp, &item.id, cx))
                            .child(mover(1, Key::ArrowDown, &item.id, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .typed(Type::Body)
                                    .text_color(t.ink)
                                    .child(item.title.clone()),
                            )
                            .child(
                                div()
                                    .typed(Type::Meta)
                                    .text_color(t.ink_dim)
                                    .line_clamp(2)
                                    .child(item.summary.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("lead-remove:{}", item.id)))
                            .text_color(t.ink_4)
                            .cursor_pointer()
                            .hover(move |s| s.text_color(t.ink))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_lead_item(&project_path, &remove_id, window, cx)
                            }))
                            .child(icon(Key::Close, Size::Xs)),
                    ),
            ));
        }
        Some(
            tracked(
                "lead-panel",
                div()
                    .relative()
                    .w(zpx(300.0))
                    .flex_none()
                    .p(zpx(12.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(8.0))
                    .border_l_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .child(
                        div()
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child(format!("QUEUE · {}", items.len())),
                    )
                    .child(list),
            )
            .into_any_element(),
        )
    }

    pub fn render_lead_dock(
        &mut self,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lead = self.lead_for(project, cx)?;
        let t = tokens(cx);
        if self.lead_ask.as_ref().is_none_or(|(p, _)| p != project) {
            let (nav, path) = (cx.entity().downgrade(), project.to_string());
            let ask = cx.new(|cx| LeadAsk::new(nav, path.clone(), window, cx));
            self.lead_ask = Some((path, ask));
        }
        let ask = self.lead_ask.as_ref().map(|(_, a)| a.clone())?;
        Some(
            tracked(
                "lead-dock",
                div()
                    .relative()
                    .flex_none()
                    .px(zpx(16.0))
                    .py(zpx(8.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .border_t_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(6.0))
                            .typed(Type::Ui)
                            .child(icon(Key::Lead, Size::Sm))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child("Lead Engineer"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Meta)
                                    .text_color(t.ink_dim)
                                    .child(lead.summary.unwrap_or_else(|| "No replies yet".into())),
                            ),
                    )
                    .child(tracked(
                        "lead-dock-input",
                        div().relative().flex().child(ask),
                    )),
            )
            .into_any_element(),
        )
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
                let (nav, path) = (cx.entity().downgrade(), project.to_string());
                let ask = cx.new(|cx| LeadAsk::new(nav, path.clone(), window, cx));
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
        ask: gpui::WeakEntity<LeadAsk>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let messaged = project.clone();
        self.rpc(
            move |c| async move { c.message_lead(project, text).await },
            move |this, result, window, cx| {
                let sent = result.is_ok();
                if sent {
                    cx.emit(crate::navigation::NavEvent::LeadMessaged(messaged));
                }
                let _ = ask.update(cx, |a, cx| {
                    a.sending = false;
                    if sent {
                        a.input.update(cx, |i, cx| i.set_value("", window, cx));
                    }
                });
                if let Err(e) = result {
                    this.fail(&e, cx);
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = project.to_string();
        self.rpc(
            move |c| async move { c.reorder_lead_queue(project, ids).await },
            |this, result, _, cx| {
                if let Err(e) = result {
                    this.fail(&e, cx);
                }
            },
            window,
            cx,
        );
    }

    pub fn remove_lead_item(
        &mut self,
        project: &str,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (project, id) = (project.to_string(), id.to_string());
        self.rpc(
            move |c| async move { c.remove_lead_queue_item(project, id).await },
            |this, result, _, cx| {
                if let Err(e) = result {
                    this.fail(&e, cx);
                }
            },
            window,
            cx,
        );
    }

    pub fn lead_dump(&self, cx: &App) -> Value {
        let Some(project) = self.route.project_path() else {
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
        json!({
            "ask": ask.map(|a| a.input.read(cx).value().to_string()),
            "sending": ask.is_some_and(|a| a.sending),
            "workstream": lead.workstream_id,
            "session": lead.session_id,
            "driving": lead.driving,
            "panel": !self.state.lead_panel_hidden,
            "queue": self.queued(project, cx).map(|q| q.iter().map(|i| i.id.clone()).collect::<Vec<_>>()),
        })
    }
}
