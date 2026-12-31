use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, Entity, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, deferred, div,
};
use gpui_component::FocusTrapElement as _;
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_models::{
    LEAD_UNATTENDED_MAX, LeadHandoverState, LeadMessage, LeadMessageKind, LeadMessageState,
    LeadReview, LeadReviewDecision, LeadReviewReason, LeadRisk, LeadThread, LeadView,
};
use hyprlayer_proto::WireError;
use hyprlayer_ui::button::{Look, Scale, small_icon_button, web_button_state};
use hyprlayer_ui::checkbox::checkbox;
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::markdown;
use hyprlayer_ui::popover::{PAGE_LAYER, end_aligned, panel};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::dock::LeadDockView;
use super::threads::{at_time, read_thread};
use crate::error::{UiError, error_note_raw};
use crate::events::{self, Topic};
use crate::features::projects::row;
use crate::keymap::Dismiss;
use crate::navigation::toast::{Above, BOTTOM, RIGHT, Raised, keep_clear};
use crate::navigation::{Navigation, Route};
use crate::query::{Query, fetch};
use crate::services::Services;

const ID: &str = "lead-reviews";
const PANEL: &str = "lead-reviews:panel";
const CARD: &str = "lead-review-card";
const BUTTON_W: f32 = 48.0;
const PANEL_W: f32 = 500.0;
const PANEL_FITS: f32 = 780.0;
const CARD_W: f32 = 460.0;
const CARD_SHARE: f32 = 0.6;
const SO_FAR: usize = 6;

async fn read_reviews(client: Arc<RpcClient>, _: ()) -> Result<Vec<LeadReview>, WireError> {
    if !client.server_features().lead_threads {
        return Ok(Vec::new());
    }
    // server-compat: gated on lead_threads
    client.list_lead_reviews().await
}

pub(super) fn sent_back(message: &LeadMessage) -> bool {
    message.state != LeadMessageState::Waiting
        && (message.handover.as_ref()).is_some_and(|h| h.state == LeadHandoverState::SentBack)
}

fn asking_project(review: &LeadReview) -> Option<&str> {
    (review.thread.parties.iter())
        .find(|party| party.name == review.message.from)?
        .path
        .as_deref()
}

fn ask(message: &LeadMessage) -> String {
    match sent_back(message) {
        true => format!("Sent back by {}", message.to),
        false => format!("Message to {}", message.to),
    }
}

fn risk_word(risk: LeadRisk) -> &'static str {
    match risk {
        LeadRisk::Release => "RELEASE",
        LeadRisk::DataLoss => "DELETES DATA",
        LeadRisk::ForcePush => "FORCE-PUSH",
        LeadRisk::Secrets => "SECRETS OR PERMISSIONS",
    }
}

pub(super) fn risk_chips(message: &LeadMessage, cx: &App) -> Vec<Div> {
    let t = tokens(cx);
    (message.risks.iter())
        .map(|risk| row::tag(risk_word(*risk), t.bad_ink, t.bad.opacity(0.14)))
        .collect()
}

pub(super) fn why(message: &LeadMessage) -> Option<String> {
    match (sent_back(message), message.review) {
        (true, _) => message.handover.as_ref()?.reason.clone(),
        (false, Some(LeadReviewReason::Unattended)) => Some(format!(
            "{LEAD_UNATTENDED_MAX} messages since you last stepped in or work last moved."
        )),
        (false, Some(LeadReviewReason::SentBack)) => {
            Some("It replaces a handover that was sent back.".into())
        }
        (false, _) => None,
    }
}

pub(super) fn quiet(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .mt(zpx(10.0))
        .px(zpx(12.0))
        .py(zpx(8.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.surface)
        .text_color(t.ink_2)
}

pub(super) fn text_link(id: String, label: &'static str, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    tracked(
        id.clone(),
        div()
            .id(SharedString::from(id))
            .relative()
            .flex_none()
            .cursor_pointer()
            .tab_index(0)
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .hover(move |s| s.text_color(t.ink))
            .focus_visible(move |s| s.text_color(t.ink))
            .child(label),
    )
}

pub(super) fn prose(
    store: &markdown::Store,
    key: &str,
    text: &str,
    ty: Type,
    cx: &App,
) -> Option<Div> {
    store.get(key).map(|state| {
        div().w_full().min_w_0().flex().flex_col().child(
            markdown::view_typed(state, ty, cx)
                .markdown_extensions(markdown::every_word())
                .mt(-markdown::lead(text)),
        )
    })
}

pub(super) fn decisions(
    reviews: &WeakEntity<LeadReviews>,
    message: &LeadMessage,
    busy: bool,
    cx: &App,
) -> [hyprlayer_ui::button::ButtonFrame; 2] {
    let label = match (sent_back(message), message.review) {
        (true, _) => "Approve",
        (false, Some(LeadReviewReason::Unattended)) => "Send and let them continue",
        (false, _) => "Send",
    };
    let button = |verb: &str, label: &'static str, look: Look, decision: LeadReviewDecision| {
        let id = format!("lead-review:{}:{verb}", message.id);
        let (reviews, message) = (reviews.clone(), message.id.clone());
        let el = web_button_state(
            SharedString::from(id.clone()),
            label,
            look,
            Scale::Md,
            false,
            busy,
            cx,
        )
        .tab_index(0)
        .when(!busy, |el| {
            el.on_click(move |_, _, cx| {
                let _ = reviews.update(cx, |r, cx| r.decide(&message, decision, cx));
            })
        });
        tracked(id, el)
    };
    [
        button("send", label, Look::Accent, LeadReviewDecision::Approve),
        button(
            "decline",
            "Decline",
            Look::Ghost,
            LeadReviewDecision::Decline,
        ),
    ]
}

struct Full {
    thread: Entity<Query<String, Option<LeadThread>>>,
    _observe: Subscription,
}

struct CardPlace {
    right: f32,
    dock: Rc<Cell<f32>>,
    width: f32,
    height: f32,
    reading: Option<String>,
}

pub struct LeadReviews {
    services: Services,
    leads: Entity<Query<(), Vec<LeadView>>>,
    waiting: Entity<Query<(), Vec<LeadReview>>>,
    allow_rest: HashSet<String>,
    full: HashMap<String, Full>,
    deciding: HashSet<String>,
    failed: Option<(String, UiError)>,
    put_away: HashSet<String>,
    prose: markdown::Store,
    open: bool,
    open_next: bool,
    first: Option<String>,
    button: FocusHandle,
    focus: FocusHandle,
    card: FocusHandle,
    restore: Option<FocusHandle>,
    _observe: Subscription,
}

impl LeadReviews {
    pub(crate) fn new(
        services: Services,
        leads: Entity<Query<(), Vec<LeadView>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let waiting = services.query((), &[Topic::LeadThreads], fetch(read_reviews), cx);
        let observe = cx.observe(&waiting, |this, _, cx| this.follow(cx));
        Self {
            services,
            leads,
            waiting,
            allow_rest: HashSet::new(),
            full: HashMap::new(),
            deciding: HashSet::new(),
            failed: None,
            put_away: HashSet::new(),
            prose: markdown::Store::default(),
            open: false,
            open_next: false,
            first: None,
            button: cx.focus_handle().tab_index(0).tab_stop(true),
            focus: cx.focus_handle(),
            card: cx.focus_handle().tab_index(0).tab_stop(true),
            restore: None,
            _observe: observe,
        }
    }

    fn list<'a>(&self, cx: &'a App) -> &'a [LeadReview] {
        self.waiting.read(cx).last().map_or(&[], Vec::as_slice)
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let list = self.list(cx).to_vec();
        let waits = |id: &String| list.iter().any(|r| r.message.id == *id);
        self.allow_rest.retain(waits);
        self.put_away.retain(waits);
        self.full.retain(|id, _| waits(id));
        self.failed.take_if(|(id, _)| !waits(id));
        self.open &= !list.is_empty();
        for review in &list {
            let message = &review.message;
            let texts = [
                ("summary", Some(message.summary.clone())),
                ("text", Some(message.text.clone())),
                ("why", why(message)),
            ];
            for (part, text) in texts {
                if let Some(text) = text {
                    self.prose
                        .sync(&format!("{part}:{}", message.id), &text, cx);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn shown(&self) -> bool {
        self.open
    }

    pub(crate) fn waiting_in<'a>(&self, project: &str, cx: &'a App) -> Option<&'a LeadReview> {
        (self.list(cx).iter()).find(|r| asking_project(r) == Some(project))
    }

    pub(crate) fn lead_ask(&self, workstream: &str, cx: &App) -> Option<String> {
        if self.list(cx).is_empty() {
            return None;
        }
        let leads = self.leads.read(cx).last()?;
        let lead = (leads.iter()).find(|l| l.workstream_id.as_deref() == Some(workstream))?;
        self.waiting_in(&lead.project_path, cx)
            .map(|review| ask(&review.message))
    }

    pub(crate) fn open_for(&mut self, workstream: &str, cx: &mut Context<Self>) {
        if self.lead_ask(workstream, cx).is_some() {
            self.open_next = true;
            cx.notify();
        }
    }

    pub(crate) fn decided(&self, message: &str, cx: &App) -> bool {
        (self.waiting.read(cx).fresh(cx)).is_some_and(|l| l.iter().all(|r| r.message.id != message))
    }

    pub(crate) fn open_at(&mut self, message: String, cx: &mut Context<Self>) {
        if self.list(cx).iter().any(|r| r.message.id == message) {
            self.first = Some(message);
            self.open_next = true;
            cx.notify();
        }
    }

    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.list(cx).is_empty() {
            return;
        }
        self.open = true;
        self.restore = window.focused(cx).filter(|f| f != &self.button);
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.first = None;
        if self.focus.contains_focused(window, cx) {
            self.give_back_focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        }
    }

    fn give_back_focus(&mut self, window: &mut Window, cx: &mut App) {
        match self.restore.take() {
            Some(f) => f.focus(window, cx),
            None => window.blur(cx),
        }
    }

    fn put_card_away(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = (self.list(cx).iter())
            .map(|r| r.message.id.clone())
            .collect();
        self.put_away.extend(ids);
        if self.card.contains_focused(window, cx) {
            window.blur(cx);
        }
        cx.notify();
    }

    pub(super) fn deciding(&self, message: &str) -> bool {
        self.deciding.contains(message)
    }

    pub(super) fn failure(
        &self,
        message: &str,
        this: &WeakEntity<Self>,
        cx: &App,
    ) -> Option<AnyElement> {
        let (_, error) = self.failed.as_ref().filter(|(id, _)| id == message)?;
        let this = this.clone();
        let dismiss: hyprlayer_ui::button::OnClick = Box::new(move |_, _, cx| {
            let _ = this.update(cx, |r, cx| {
                r.failed = None;
                cx.notify();
            });
        });
        Some(
            div()
                .mt(zpx(10.0))
                .child(error_note_raw(
                    format!("lead-review:{message}:error"),
                    error,
                    Some(dismiss),
                    cx,
                ))
                .into_any_element(),
        )
    }

    pub(super) fn decide(
        &mut self,
        message: &str,
        decision: LeadReviewDecision,
        cx: &mut Context<Self>,
    ) {
        let id = message.to_string();
        if !self.deciding.insert(id.clone()) {
            return;
        }
        let decision = match decision {
            LeadReviewDecision::Approve if self.allow_rest.contains(&id) => {
                LeadReviewDecision::ApproveThread
            }
            other => other,
        };
        self.failed = None;
        let asked = id.clone();
        self.services.call(
            move |c| async move {
                // server-compat: gated on lead_threads
                c.decide_lead_review(asked, decision, None).await
            },
            move |this: &mut Self, result, cx| {
                this.deciding.remove(&id);
                match result {
                    Ok(_) => this.waiting.update(cx, |q, cx| {
                        let left = (q.last().into_iter().flatten())
                            .filter(|r| r.message.id != id)
                            .cloned()
                            .collect();
                        q.set(left, cx);
                        q.invalidate(cx);
                    }),
                    Err(e) => {
                        this.failed = Some((id, e));
                        this.waiting.update(cx, |q, cx| q.invalidate(cx));
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn toggle_full(&mut self, review: &LeadReview, cx: &mut Context<Self>) {
        let id = review.message.id.clone();
        if self.full.remove(&id).is_none() {
            let key = review.thread.id.clone();
            let thread = self.services.scoped_query(
                key.clone(),
                &[Topic::LeadThreads],
                events::for_lead_thread(key),
                fetch(read_thread),
                cx,
            );
            let observe = cx.observe(&thread, |this, thread, cx| {
                let messages = (thread.read(cx).last().cloned().flatten())
                    .map(|thread| thread.messages)
                    .unwrap_or_default();
                for m in &messages {
                    this.prose
                        .sync(&format!("summary:{}", m.id), &m.summary, cx);
                }
                cx.notify();
            });
            self.full.insert(
                id,
                Full {
                    thread,
                    _observe: observe,
                },
            );
        }
        cx.notify();
    }

    fn so_far(&self, review: &LeadReview, cx: &App) -> Option<Div> {
        let t = tokens(cx);
        let thread = self.full.get(&review.message.id)?.thread.read(cx);
        let before: Vec<&LeadMessage> = (thread.last()?.as_ref()?.messages.iter())
            .take_while(|m| m.id != review.message.id)
            .filter(|m| m.kind != LeadMessageKind::Report)
            .filter(|m| m.state != LeadMessageState::Declined)
            .collect();
        let rows = before.iter().skip(before.len().saturating_sub(SO_FAR));
        (!before.is_empty()).then(|| {
            div()
                .mt(zpx(10.0))
                .flex()
                .flex_col()
                .gap(zpx(5.0))
                .children(rows.map(|m| {
                    div()
                        .flex()
                        .items_baseline()
                        .gap(zpx(10.0))
                        .child(
                            div()
                                .flex_none()
                                .w(zpx(78.0))
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(m.from.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .typed(Type::Body)
                                .text_color(t.ink_2)
                                .children(prose(
                                    &self.prose,
                                    &format!("summary:{}", m.id),
                                    &m.summary,
                                    Type::Body,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .flex_none()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(at_time(m.created_at)),
                        )
                }))
        })
    }

    fn item(
        &self,
        review: &LeadReview,
        first: bool,
        close: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let message = &review.message;
        let id = message.id.clone();
        let back = sent_back(message);
        let (from, to) = match back {
            true => (&message.to, &message.from),
            false => (&message.from, &message.to),
        };
        let word = match (back, message.kind) {
            (true, _) => "Sent back",
            (false, LeadMessageKind::Handover) => "Handover",
            (false, _) => "Message",
        };
        let full = self.full.contains_key(&id);
        let toggle = {
            let review = review.clone();
            text_link(
                format!("lead-review:{id}:full"),
                if full { "Hide full text" } else { "Full text" },
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_full(&review, cx)))
        };
        let head = div()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .child(div().flex_none().size(zpx(7.0)).rounded_full().bg(t.warn))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(5.0))
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(div().min_w_0().truncate().child(from.clone()))
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.ink_dim)
                            .child(icon(Key::External, Size::Xs)),
                    )
                    .child(div().min_w_0().truncate().child(to.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(word),
            )
            .child(toggle)
            .children(close);
        let line = |part: &str, text: &str| {
            prose(&self.prose, &format!("{part}:{id}"), text, Type::Body, cx)
        };
        let title = message.title.as_ref().map(|title| {
            div()
                .mt(zpx(8.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(zpx(8.0))
                .typed(Type::Body)
                .text_color(t.ink)
                .child(div().min_w_0().child(title.clone()))
                .children(risk_chips(message, cx))
        });
        let chips = (message.title.is_none() && !message.risks.is_empty()).then(|| {
            div()
                .mt(zpx(8.0))
                .flex()
                .flex_wrap()
                .gap(zpx(8.0))
                .children(risk_chips(message, cx))
        });
        let summary = (!back || full).then(|| {
            div()
                .mt(zpx(if title.is_some() { 3.0 } else { 8.0 }))
                .text_color(if title.is_some() { t.ink_2 } else { t.ink })
                .children(line("summary", &message.summary))
        });
        let reason = why(message).map(|text| quiet(cx).children(line("why", &text)));
        let text = (full && message.text != message.summary)
            .then(|| quiet(cx).children(line("text", &message.text)));
        let allow = (message.kind == LeadMessageKind::Message
            && message.review == Some(LeadReviewReason::Modes))
        .then(|| {
            let on = self.allow_rest.contains(&id);
            let key = format!("lead-review:{id}:allow");
            let message = id.clone();
            tracked(
                key.clone(),
                div()
                    .id(SharedString::from(key))
                    .relative()
                    .ml_auto()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(zpx(7.0))
                    .cursor_pointer()
                    .tab_index(0)
                    .typed(Type::Ui)
                    .text_color(t.ink_2)
                    .focus_visible(move |s| s.text_color(t.ink))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.allow_rest.remove(&message) {
                            this.allow_rest.insert(message.clone());
                        }
                        cx.notify();
                    }))
                    .child(checkbox(on, 15.0, cx))
                    .child("Allow the rest of this thread"),
            )
        });
        let so_far = full.then(|| self.so_far(review, cx)).flatten();
        let this = cx.weak_entity();
        let failure = self.failure(&id, &this, cx);
        let buttons = decisions(&this, message, self.deciding(&id), cx);
        let key = format!("lead-review:{id}");
        tracked(
            key,
            div()
                .relative()
                .flex()
                .flex_col()
                .px(zpx(14.0))
                .pt(zpx(12.0))
                .pb(zpx(14.0))
                .when(!first, |el| el.border_t_1().border_color(t.edge_2))
                .child(head)
                .children(so_far)
                .children(title)
                .children(chips)
                .children(summary)
                .children(reason)
                .children(text)
                .children(failure)
                .child(
                    div()
                        .mt(zpx(12.0))
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .children(buttons)
                        .children(allow),
                ),
        )
        .into_any_element()
    }

    fn render_panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let mut list = self.list(cx).to_vec();
        list.sort_by_key(|r| self.first.as_ref() != Some(&r.message.id));
        let items: Vec<AnyElement> = (list.iter())
            .map(|review| self.item(review, false, None, cx))
            .collect();
        tracked(
            PANEL,
            panel(cx)
                .p_0()
                .w(zpx(PANEL_W))
                .border_color(t.line_strong)
                .id(PANEL)
                .relative()
                .block_mouse_except_scroll()
                .child(
                    div()
                        .h(zpx(38.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(zpx(14.0))
                        .child(
                            div()
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child("For you to review"),
                        )
                        .child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(list.len().to_string()),
                        ),
                )
                .children(items),
        )
        .focus_trap("lead-reviews:trap", &self.focus)
    }

    fn on_card<'a>(&self, reading: Option<&str>, cx: &'a App) -> Option<&'a LeadReview> {
        (self.list(cx).iter())
            .filter(|_| !self.open)
            .filter(|r| Some(r.thread.id.as_str()) != reading)
            .find(|r| !self.put_away.contains(&r.message.id))
    }

    fn render_card(&self, at: CardPlace, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let review = self.on_card(at.reading.as_deref(), cx)?.clone();
        let close = tracked(
            "lead-review-card:hide",
            small_icon_button("lead-review-card:hide", false, Ground::Panel, cx)
                .mr(zpx(-6.0))
                .tab_index(0)
                .focus_visible(move |s| s.bg(t.panel_2).text_color(t.ink))
                .tooltip(|window, cx| Tooltip::new("Hide").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.put_card_away(window, cx)))
                .child(icon(Key::Close, Size::Sm)),
        )
        .into_any_element();
        let item = self.item(&review, true, Some(close), cx);
        let card = div()
            .id(CARD)
            .relative()
            .key_context("Desktop")
            .track_focus(&self.card)
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.put_card_away(window, cx)))
            .occlude()
            .w(zpx(at.width))
            .max_h(zpx(at.height))
            .overflow_y_scroll()
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.line_strong)
            .bg(t.panel)
            .shadow(elevation::pop(cx))
            .child(item);
        let placed = div()
            .absolute()
            .right(zpx(at.right))
            .bottom(zpx(BOTTOM))
            .child(keep_clear(tracked(CARD, div().relative().child(card))));
        Some(
            deferred(Raised {
                el: placed.into_any_element(),
                above: Above::Asks { dock: at.dock },
            })
            .with_priority(PAGE_LAYER - 1)
            .into_any_element(),
        )
    }

    pub(crate) fn dump(&self, reading: Option<&str>, cx: &App) -> Value {
        json!({
            "open": self.open,
            "card": self.on_card(reading, cx).map(|r| r.message.id.clone()),
            "items": self.list(cx).iter().map(|r| json!({
                "id": r.message.id,
                "thread": r.thread.id,
                "ask": ask(&r.message),
                "reason": r.reason.as_str(),
                "summary": r.message.summary,
                "full": self.full.contains_key(&r.message.id),
                "allowRest": self.allow_rest.contains(&r.message.id),
            })).collect::<Vec<_>>(),
            "reads": self.list(cx).iter().map(|r| (r.message.id.clone(), json!({
                "summary": self.prose.reads(&format!("summary:{}", r.message.id), cx),
                "text": self.prose.reads(&format!("text:{}", r.message.id), cx),
            }))).collect::<serde_json::Map<_, _>>(),
            "error": self.failed.as_ref().map(|(_, e)| e.message.clone()),
        })
    }
}

impl Render for LeadReviews {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if std::mem::take(&mut self.open_next) {
            let this = cx.entity();
            window.defer(cx, move |window, cx| {
                this.update(cx, |r, cx| r.show(window, cx))
            });
        }
        if !self.open && self.focus.contains_focused(window, cx) {
            let restore = self.restore.take();
            window.defer(cx, move |window, cx| match restore {
                Some(f) => f.focus(window, cx),
                None => window.blur(cx),
            });
        }
        let count = self.list(cx).len();
        let open = self.open;
        let button = (count > 0).then(|| {
            tracked(
                ID,
                div()
                    .id(ID)
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .gap(zpx(5.0))
                    .h(zpx(24.0))
                    .min_w(zpx(BUTTON_W))
                    .px(zpx(7.0))
                    .rounded(zpx(3.0))
                    .border_1()
                    .border_color(t.edge)
                    .cursor_pointer()
                    .text_color(t.ink)
                    .track_focus(&self.button)
                    .map(|el| match open {
                        true => el.bg(t.panel_2),
                        false => el
                            .tooltip(|window, cx| {
                                Tooltip::new("For you to review").build(window, cx)
                            })
                            .hover(move |s| s.bg(t.edge.opacity(0.6)))
                            .focus_visible(move |s| s.bg(t.edge.opacity(0.6))),
                    })
                    .child(icon(Key::Sessions, Size::Sm))
                    .child(
                        div()
                            .typed(Type::Meta)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.tints.q_label)
                            .child(count.to_string()),
                    )
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _, window, cx| match this.open {
                        true => this.close(window, cx),
                        false => this.show(window, cx),
                    })),
            )
        });
        let panel = open.then(|| {
            let this = cx.entity().downgrade();
            let dismiss = move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |r, cx| r.close(window, cx));
            };
            let panel = self.render_panel(cx);
            let width = f32::from(window.viewport_size().width) / LeadDockView::css_px(window);
            end_aligned(
                ID,
                (width >= PANEL_FITS).then(|| zpx(BUTTON_W)),
                zpx(10.0),
                panel,
                dismiss,
                window,
                cx,
            )
        });
        div()
            .relative()
            .key_context("Desktop")
            .on_action(
                cx.listener(|this, _: &Dismiss, window, cx| match this.open {
                    true => this.close(window, cx),
                    false => cx.propagate(),
                }),
            )
            .children(button)
            .children(panel)
    }
}

impl Navigation {
    pub(crate) fn lead_reading(&self, cx: &App) -> Option<String> {
        match &self.route {
            Route::Project { path, item: None } => self.lead_dock.read(cx).reading(path, cx),
            _ => None,
        }
    }

    pub(crate) fn render_review_card(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let css = LeadDockView::css_px(window);
        let view = window.viewport_size();
        let (width, height) = (f32::from(view.width) / css, f32::from(view.height) / css);
        let right = RIGHT + self.toast_aside_width();
        let at = CardPlace {
            right,
            dock: match self.route {
                Route::Project { item: None, .. } => self.lead_dock.read(cx).docked_height(),
                _ => Rc::default(),
            },
            width: CARD_W.min(width - right - RIGHT).max(0.0),
            height: height * CARD_SHARE,
            reading: self.lead_reading(cx),
        };
        (self.lead_reviews).update(cx, |reviews, cx| reviews.render_card(at, cx))
    }
}
