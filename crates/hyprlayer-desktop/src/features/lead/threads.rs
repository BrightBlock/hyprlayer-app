use std::collections::HashSet;
use std::sync::Arc;

use chrono::Local;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, Entity, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_models::{
    LeadEvent, LeadHandoverState, LeadMessage, LeadMessageKind, LeadMessageState, LeadParty,
    LeadQueueItem, LeadThread, LeadThreadBrief,
};
use hyprlayer_proto::WireError;
use hyprlayer_ui::button::small_icon_button;
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::markdown;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::switch::track;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::dock::LeadDockView;
use super::kept::Kept;
use super::reviews::{LeadReviews, decisions, prose, quiet, risk_chips, sent_back, text_link, why};
use crate::events::{self, Topic};
use crate::features::dashboard::fleet::Activity;
use crate::features::library::model::mail_time;
use crate::features::projects::face::{Look, letter_tile};
use crate::features::projects::row;
use crate::keymap::Dismiss;
use crate::navigation::Navigation;
use crate::query::{Query, fetch};
use crate::services::Services;

const COLUMN: f32 = 706.0;
const SHOWN_WHOLE: usize = 800;

async fn read_threads(
    client: Arc<RpcClient>,
    project: String,
) -> Result<Vec<LeadThreadBrief>, WireError> {
    if !client.server_features().lead_threads {
        return Ok(Vec::new());
    }
    // server-compat: gated on lead_threads
    client.list_lead_threads(project).await
}

pub(crate) async fn read_thread(
    client: Arc<RpcClient>,
    id: String,
) -> Result<Option<LeadThread>, WireError> {
    if !client.server_features().lead_threads {
        return Ok(None);
    }
    // server-compat: gated on lead_threads
    client.get_lead_thread(id).await.map(Some)
}

pub(super) fn at_time(ms: f64) -> String {
    match mail_time((ms, false), Local::now()) {
        day if day == "Yesterday" => "yesterday".into(),
        time => time,
    }
}

pub(super) fn plain(text: &str) -> String {
    text.replace('`', "")
}

fn can_clear(thread: &LeadThreadBrief) -> bool {
    thread.waiting == 0
        && !thread.active_handover
        && !matches!(
            thread.handover,
            Some(LeadHandoverState::Accepted | LeadHandoverState::Blocked)
        )
        && !thread.working
}

fn brief_line(thread: &LeadThreadBrief) -> String {
    let when = at_time(thread.updated_at);
    let state = match thread.handover {
        _ if thread.waiting > 0 => return "waiting for you".into(),
        Some(LeadHandoverState::Done) => return format!("done · {when}"),
        _ if thread.working => "working".into(),
        Some(LeadHandoverState::Accepted) => "accepted".into(),
        Some(LeadHandoverState::Offered) => "offered".into(),
        Some(state) => format!("{} · {when}", state.as_str().replace('_', " ")),
        None => when,
    };
    match thread.allowed {
        true => format!("{state} · allowed"),
        false => state,
    }
}

fn event_line(message: &LeadMessage) -> String {
    let from = &message.from;
    let line = match message.event {
        Some(LeadEvent::Accepted) => format!("{from} accepted the handover"),
        Some(LeadEvent::SentBack) => format!("{from} sent it back"),
        Some(LeadEvent::Declined) => format!("{from} declined it"),
        Some(LeadEvent::Done) => format!("{from} finished it"),
        Some(LeadEvent::Blocked) => format!("{from} is blocked"),
        Some(LeadEvent::Removed) => format!("It was removed from {from}'s queue"),
        Some(LeadEvent::UserApproved) => "You approved it".into(),
        Some(LeadEvent::UserDeclined) => "You declined it".into(),
        Some(LeadEvent::Undelivered) => "It was not delivered".into(),
        None => message.text.clone(),
    };
    match message.reason.as_deref() {
        Some(reason) => format!("{line}: {reason}"),
        None => line,
    }
}

fn told_twice(a: &LeadMessage, b: &LeadMessage) -> bool {
    a.kind == LeadMessageKind::Report
        && a.event.is_some()
        && (a.kind, a.event, &a.reply_to) == (b.kind, b.event, &b.reply_to)
}

struct Page {
    project: String,
    id: String,
    thread: Entity<Query<String, Option<LeadThread>>>,
    prose: markdown::Store,
    full: HashSet<String>,
    seen: usize,
    allowing: bool,
    scroll: ScrollHandle,
    _observe: Subscription,
}

struct Threads {
    project: String,
    list: Entity<Query<String, Vec<LeadThreadBrief>>>,
    _observe: Subscription,
}

pub struct LeadThreads {
    nav: WeakEntity<Navigation>,
    services: Services,
    reviews: Entity<LeadReviews>,
    threads: Option<Threads>,
    kept: Kept<Vec<LeadThreadBrief>>,
    page: Option<Page>,
    focus: FocusHandle,
    _reviews: Subscription,
}

impl LeadThreads {
    pub(crate) fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        reviews: Entity<LeadReviews>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&reviews, |this, _, cx| {
            if this.page.is_some() {
                cx.notify();
            }
        });
        Self {
            nav,
            services,
            reviews,
            threads: None,
            kept: Kept::default(),
            page: None,
            focus: cx.focus_handle(),
            _reviews: observe,
        }
    }

    pub(super) fn follow_project(&mut self, project: Option<&str>, cx: &mut Context<Self>) {
        if self.threads.as_ref().map(|t| t.project.as_str()) == project {
            return;
        }
        self.page = None;
        let connection = self.services.connection.clone();
        if let Some(left) = self.threads.take() {
            (self.kept).keep(&left.project, &left.list, &connection, cx);
        }
        self.threads = project.map(|project| {
            let last = self.kept.of(project, &connection, cx);
            let list = self.services.scoped_query(
                project.to_string(),
                &[Topic::LeadThreads],
                events::for_project(project.to_string()),
                fetch(read_threads),
                cx,
            );
            list.update(cx, |list, _| list.seed(last));
            Threads {
                project: project.to_string(),
                _observe: cx.observe(&list, |_, _, cx| cx.notify()),
                list,
            }
        });
        cx.notify();
    }

    fn list<'a>(&self, project: &str, cx: &'a App) -> &'a [LeadThreadBrief] {
        (self.threads.as_ref())
            .filter(|t| t.project == project)
            .and_then(|t| t.list.read(cx).last())
            .map_or(&[], Vec::as_slice)
    }

    pub(super) fn has_waiting(&self, project: &str, cx: &App) -> bool {
        self.list(project, cx).iter().any(|t| t.waiting > 0)
    }

    pub(super) fn reading(&self, project: &str) -> Option<&str> {
        (self.page.as_ref())
            .filter(|page| page.project == project)
            .map(|page| page.id.as_str())
    }

    fn open(&mut self, project: &str, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let thread = self.services.scoped_query(
            id.to_string(),
            &[Topic::LeadThreads],
            events::for_lead_thread(id.to_string()),
            fetch(read_thread),
            cx,
        );
        let observe = cx.observe(&thread, |this, _, cx| this.follow_page(cx));
        self.page = Some(Page {
            project: project.to_string(),
            id: id.to_string(),
            thread,
            prose: markdown::Store::default(),
            full: HashSet::new(),
            seen: 0,
            allowing: false,
            scroll: ScrollHandle::new(),
            _observe: observe,
        });
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        if self.page.take().is_some() {
            cx.notify();
        }
    }

    fn follow_page(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &mut self.page else {
            return;
        };
        let messages = (page.thread.read(cx).last().cloned().flatten())
            .map(|thread| thread.messages)
            .unwrap_or_default();
        for message in &messages {
            let texts = [
                ("summary", Some(message.summary.clone())),
                ("text", Some(message.text.clone())),
                ("why", why(message)),
            ];
            for (part, text) in texts {
                if let Some(text) = text {
                    page.prose
                        .sync(&format!("{part}:{}", message.id), &text, cx);
                }
            }
        }
        if messages.len() > page.seen {
            page.seen = messages.len();
            page.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    fn clear(&mut self, id: &str, up_to_seq: i64, cx: &mut Context<Self>) {
        if self.page.as_ref().is_some_and(|p| p.id == id) {
            self.page = None;
        }
        let thread_id = id.to_string();
        self.services.call(
            move |c| async move {
                if !c.server_features().lead_thread_clear {
                    return Ok(());
                }
                // server-compat: gated on lead_thread_clear
                c.clear_lead_thread(thread_id, up_to_seq).await
            },
            |this: &mut Self, result, cx| {
                if let Err(e) = result {
                    let _ = this.nav.update(cx, |n, cx| n.fail(&e, cx));
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn allow(&mut self, allowed: bool, cx: &mut Context<Self>) {
        let Some(page) = self.page.as_mut().filter(|page| !page.allowing) else {
            return;
        };
        page.allowing = true;
        let id = page.id.clone();
        self.services.call(
            move |c| async move {
                // server-compat: gated on lead_threads
                c.allow_lead_thread(id, allowed).await
            },
            |this: &mut Self, result, cx| {
                if let Some(page) = &mut this.page {
                    page.allowing = false;
                    page.thread.update(cx, |q, cx| q.invalidate(cx));
                }
                if let Err(e) = result {
                    let _ = this.nav.update(cx, |n, cx| n.fail(&e, cx));
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn tile(&self, party: &LeadParty, size: f32, kind: &str, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let look = Look::bare(size);
        (party.path.as_deref())
            .zip(self.nav.upgrade())
            .and_then(|(path, nav)| {
                let sidebar = nav.read(cx).sidebar.read(cx);
                sidebar.project_tile(path, look, kind, t, cx)
            })
            .unwrap_or_else(|| letter_tile(&party.name, size, look.radius, t).into_any_element())
    }

    pub(super) fn dump(&self, project: &str, cx: &App) -> Value {
        json!({
            "threads": self.list(project, cx).iter().map(|thread| json!({
                "id": thread.id,
                "subject": plain(&thread.subject),
                "line": brief_line(thread),
            })).collect::<Vec<_>>(),
            "reading": self.reading(project),
            "messages": self.page.as_ref().and_then(|page| {
                let thread = page.thread.read(cx).last()?.as_ref()?;
                Some(thread.messages.iter().map(|m| match m.kind {
                    LeadMessageKind::Report => event_line(m),
                    _ => format!("{}: {}", m.from, m.summary),
                }).collect::<Vec<_>>())
            }),
        })
    }

    fn head(&self, page: &Page, brief: &LeadThreadBrief, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let done = brief.handover == Some(LeadHandoverState::Done);
        let chip = match (done, brief.working) {
            (true, _) => Some(row::chip(Activity::Review, t)),
            (false, true) => Some(row::chip(Activity::Working, t)),
            (false, false) => None,
        };
        let [a, b] = &brief.parties;
        let allowed = brief.allowed;
        let both_here = brief.parties.iter().all(|party| party.path.is_some());
        let switch = (both_here && (allowed || !done)).then(|| {
            tracked(
                "lead-thread:allow",
                div()
                    .id("lead-thread:allow")
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(zpx(9.0))
                    .typed(Type::Ui)
                    .text_color(t.ink)
                    .cursor_pointer()
                    .tab_index(0)
                    .when(page.allowing, |el| el.opacity(0.5))
                    .on_click(cx.listener(move |this, _, _, cx| this.allow(!allowed, cx)))
                    .child("Allow this thread")
                    .child(track(allowed, cx)),
            )
        });
        div()
            .flex_none()
            .h(zpx(44.0))
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .px(zpx(20.0))
            .border_b_1()
            .border_color(t.edge)
            .child(tracked(
                "lead-thread:back",
                small_icon_button("lead-thread:back", false, Ground::Panel, cx)
                    .tab_index(0)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                    .child(icon(Key::ArrowLeft, Size::Md)),
            ))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(plain(&brief.subject)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(format!("{} and {}", a.name, b.name)),
            )
            .children(chip)
            .child(div().flex_1())
            .children(switch)
    }

    fn event(&self, message: &LeadMessage, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let glyph = match message.event {
            Some(LeadEvent::Done | LeadEvent::UserApproved) => Key::Validate,
            Some(LeadEvent::Accepted) => Key::Tasks,
            _ => Key::Info,
        };
        div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .pl(zpx(5.0))
            .text_color(t.ink_dim)
            .child(icon(glyph, Size::Sm))
            .child(div().min_w_0().typed(Type::Ui).child(event_line(message)))
            .child(
                div()
                    .flex_none()
                    .typed(Type::Meta)
                    .child(at_time(message.created_at)),
            )
            .into_any_element()
    }

    fn full_link(&self, page: &Page, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let label = match page.full.contains(id) {
            true => "Hide full text",
            false => "Full text",
        };
        let message = id.to_string();
        text_link(format!("lead-thread:{id}:full"), label, cx)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(page) = &mut this.page
                    && !page.full.remove(&message)
                {
                    page.full.insert(message.clone());
                }
                cx.notify();
            }))
            .into_any_element()
    }

    fn words(&self, page: &Page, message: &LeadMessage, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let id = &message.id;
        let full = page.full.contains(id);
        let line = |part: &str, text: &str| {
            prose(&page.prose, &format!("{part}:{id}"), text, Type::Body, cx)
        };
        let long = message.text != message.summary;
        let (summary, text) = (
            line("summary", &message.summary),
            (long && full).then(|| quiet(cx).children(line("text", &message.text))),
        );
        let reason = why(message).map(|why| quiet(cx).children(line("why", &why)));
        let body = div().text_color(t.ink_2);
        match (&message.title, message.kind) {
            (Some(title), LeadMessageKind::Handover) => {
                let link = long.then(|| self.full_link(page, id, cx));
                body.mt(zpx(3.0))
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .px(zpx(13.0))
                    .py(zpx(11.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .typed(Type::Body)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(title.clone()),
                            )
                            .children(risk_chips(message, cx))
                            .child(div().flex_1())
                            .children(link),
                    )
                    .child(div().mt(zpx(3.0)).children(summary))
                    .children(text)
                    .children(reason)
            }
            _ if message.text.len() <= SHOWN_WHOLE => {
                body.children(line("text", &message.text)).children(reason)
            }
            _ => {
                let link = self.full_link(page, id, cx);
                body.children(summary)
                    .children(text)
                    .children(reason)
                    .child(div().mt(zpx(4.0)).flex().child(link))
            }
        }
    }

    fn bubble(
        &self,
        page: &Page,
        brief: &LeadThreadBrief,
        message: &LeadMessage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = message.id.clone();
        let waits = message.state == LeadMessageState::Waiting || sent_back(message);
        let party = (brief.parties.iter())
            .find(|party| party.name == message.from)
            .cloned()
            .unwrap_or(LeadParty {
                name: message.from.clone(),
                path: None,
            });
        let state = match message.state {
            LeadMessageState::Sending => Some("sending"),
            LeadMessageState::Declined => Some("not sent"),
            LeadMessageState::Waiting | LeadMessageState::Delivered => None,
        };
        let words = self.words(page, message, cx);
        let decide = waits.then(|| {
            let reviews = self.reviews.read(cx);
            let this = self.reviews.downgrade();
            let busy = reviews.deciding(&id);
            div().children(reviews.failure(&id, &this, cx)).child(
                div()
                    .mt(zpx(12.0))
                    .flex()
                    .gap(zpx(8.0))
                    .children(decisions(&this, message, busy, cx)),
            )
        });
        tracked(
            format!("lead-thread-message:{id}"),
            div()
                .relative()
                .flex()
                .items_start()
                .gap(zpx(12.0))
                .child(self.tile(&party, 24.0, "lead-thread", cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(waits, |el| {
                            el.rounded(zpx(5.0))
                                .border_1()
                                .border_color(t.tints.q_card_border)
                                .bg(t.tints.q_card_bg)
                                .px(zpx(14.0))
                                .py(zpx(12.0))
                                .shadow(elevation::card(cx))
                        })
                        .child(
                            div()
                                .mb(zpx(3.0))
                                .flex()
                                .items_center()
                                .gap(zpx(8.0))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .typed(Type::Body)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.ink)
                                        .child(message.from.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .typed(Type::Meta)
                                        .text_color(t.ink_dim)
                                        .child(at_time(message.created_at)),
                                )
                                .children(state.map(|state| {
                                    div()
                                        .flex_none()
                                        .typed(Type::Meta)
                                        .text_color(t.ink_dim)
                                        .child(state)
                                }))
                                .children(waits.then(|| row::chip(Activity::NeedsYou, t))),
                        )
                        .child(words)
                        .children(decide),
                ),
        )
        .into_any_element()
    }
}

impl Render for LeadThreads {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("lead-thread")
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .key_context("Desktop")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close(cx)));
        let Some(page) = self.page.take() else {
            return root;
        };
        let thread = page.thread.read(cx).last().cloned().flatten();
        let content = thread.map(|LeadThread { brief, messages }| {
            let told: Vec<&LeadMessage> = (messages.iter().enumerate())
                .filter(|(at, m)| *at == 0 || !told_twice(&messages[at - 1], m))
                .map(|(_, m)| m)
                .collect();
            let rows: Vec<AnyElement> = (told.into_iter())
                .map(|message| match message.kind {
                    LeadMessageKind::Report => self.event(message, cx),
                    _ => self.bubble(&page, &brief, message, cx),
                })
                .collect();
            [
                self.head(&page, &brief, cx).into_any_element(),
                div()
                    .id("lead-thread:messages")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&page.scroll)
                    .px(zpx(24.0))
                    .py(zpx(20.0))
                    .child(
                        div()
                            .w_full()
                            .max_w(zpx(COLUMN))
                            .mx_auto()
                            .flex()
                            .flex_col()
                            .gap(zpx(17.0))
                            .children(rows),
                    )
                    .into_any_element(),
            ]
        });
        self.page = Some(page);
        root.children(content.into_iter().flatten())
    }
}

impl LeadDockView {
    pub(super) fn thread_rows(&self, project: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let threads = self.threads.read(cx);
        let reading = threads.reading(project);
        let server_can_clear = self
            .services
            .connection
            .read(cx)
            .client()
            .is_some_and(|c| c.server_features().lead_thread_clear);
        (threads.list(project, cx).iter())
            .map(|thread| {
                let [a, b] = &thread.parties;
                let other = match a.path.as_deref() == Some(project) {
                    true => b,
                    false => a,
                };
                let key = format!("lead-thread-row:{}", thread.id);
                let (threads, project, id) = (
                    self.threads.downgrade(),
                    project.to_string(),
                    thread.id.clone(),
                );
                let selected = reading == Some(thread.id.as_str());
                let clear_btn = (server_can_clear && can_clear(thread)).then(|| {
                    let clear_key = format!("lead-thread-clear:{}", thread.id);
                    let (threads, id, last_seq) =
                        (self.threads.downgrade(), thread.id.clone(), thread.last_seq);
                    tracked(
                        clear_key.clone(),
                        div()
                            .id(SharedString::from(clear_key))
                            .relative()
                            .flex_none()
                            .text_color(t.ink_4)
                            .cursor_pointer()
                            .tab_index(0)
                            .hover(move |s| s.text_color(t.ink))
                            .focus_visible(move |s| s.text_color(t.ink))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                let _ = threads
                                    .update(cx, |threads, cx| threads.clear(&id, last_seq, cx));
                            })
                            .child(icon(Key::Close, Size::Xs)),
                    )
                });
                tracked(
                    key.clone(),
                    div()
                        .id(SharedString::from(key))
                        .relative()
                        .flex()
                        .items_center()
                        .gap(zpx(9.0))
                        .px(zpx(12.0))
                        .py(zpx(9.0))
                        .border_t_1()
                        .border_color(t.edge_2)
                        .cursor_pointer()
                        .tab_index(0)
                        .map(|el| match selected {
                            true => el.bg(t.panel_2),
                            false => el
                                .hover(move |s| s.bg(t.panel_2.opacity(0.6)))
                                .focus_visible(move |s| s.bg(t.panel_2)),
                        })
                        .on_click(move |_, window, cx| {
                            let _ = threads
                                .update(cx, |threads, cx| threads.open(&project, &id, window, cx));
                        })
                        .child(
                            self.threads
                                .read(cx)
                                .tile(other, 20.0, "lead-thread-row", cx),
                        )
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
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.ink)
                                        .child(plain(&thread.subject)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::Meta)
                                        .text_color(match thread.waiting {
                                            0 => t.ink_dim,
                                            _ => t.tints.q_label,
                                        })
                                        .child(brief_line(thread)),
                                ),
                        )
                        .children(clear_btn),
                )
                .into_any_element()
            })
            .collect()
    }

    pub(super) fn asked_by(&self, item: &LeadQueueItem, cx: &App) -> Option<Div> {
        let t = tokens(cx);
        let name = item.asked_by.clone()?;
        let threads = self.threads.read(cx);
        let party = (threads.list(&item.project_path, cx).iter())
            .flat_map(|thread| &thread.parties)
            .find(|party| party.name == name)
            .cloned()
            .unwrap_or(LeadParty {
                name: name.clone(),
                path: None,
            });
        Some(tracked(
            format!("lead-queue-from:{}", item.id),
            div()
                .relative()
                .mt(zpx(5.0))
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .child(threads.tile(&party, 15.0, "lead-queue-from", cx))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(t.ink_2)
                        .child(format!("for {name}")),
                ),
        ))
    }
}
