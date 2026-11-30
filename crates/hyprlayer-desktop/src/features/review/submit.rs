//! `SubmitReviewPopover` and `useReviewDelivery`: a verdict, then a change request handed to the
//! implement agent and marked delivered only once the agent has the text.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, AppContext as _, Context, Entity, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, WeakEntity, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Escape, InputEvent, Textarea, TextareaState};
use gpui_component::{Disableable as _, Sizable as _};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::runtime::reviews::{ReviewRound, SubmitReviewRequest};
use hyprlayer_core::Harness;
use hyprlayer_models::review::ReviewVerdict;
use hyprlayer_models::{Session, Stage};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::StreamStartOpts;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::model;
use super::slots::act;
use super::ReviewTab;
use crate::error::UiError;

const REVIEW_PROMPT: &str = "hyprlayer:review";

pub struct Submit {
    verdict: ReviewVerdict,
    summary: Entity<TextareaState>,
    sending: bool,
    error: Option<UiError>,
    _events: Subscription,
}

fn verdict_name(v: ReviewVerdict) -> &'static str {
    match v {
        ReviewVerdict::Comment => "comment",
        ReviewVerdict::RequestChanges => "request_changes",
        ReviewVerdict::Approve => "approve",
    }
}

/// A round's hand-over: in flight, or out to the agent but not yet marked (so Resend only marks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    Sending,
    Sent,
}

/// Per (workstream, round), across every review tab, so no round goes out twice.
#[derive(Default)]
struct Deliveries(HashMap<(String, u32), Delivery>);

impl Global for Deliveries {}

pub fn delivering(ws: &str, cx: &App) -> bool {
    cx.try_global::<Deliveries>().is_some_and(|d| {
        d.0.iter()
            .any(|((w, _), s)| w == ws && *s == Delivery::Sending)
    })
}

/// What a delivery got to: the session that took the text, and an error if it stopped short.
struct Outcome {
    session: Option<(String, String)>,
    error: Option<UiError>,
}

/// Sends the text into the live implement session, else starts a general one with it. A start
/// is only prepared until `launch_and_converse` lands, so its stream stays open until then.
async fn hand_over(
    c: &RpcClient,
    ws: String,
    implement: Option<Session>,
    message: String,
) -> Result<(String, String), WireError> {
    if let Some(s) = implement.as_ref().filter(|s| !is_terminal(s.state)) {
        let sent = c
            .send_user_message(
                s.id.clone(),
                message.clone(),
                vec![],
                Some(REVIEW_PROMPT.into()),
                None,
                None,
            )
            .await;
        match sent {
            Ok(()) => {
                let title = s.title.clone().unwrap_or_else(|| "Implement".into());
                return Ok((s.id.clone(), title));
            }
            // Only a harness that is definitely gone falls back; any other failure may have sent.
            Err(e) if e.code != "session_not_found" => return Err(e),
            Err(_) => {}
        }
    }
    let opts = StreamStartOpts {
        harness: fresh_harness(c, implement.as_ref()).await,
        prompt_name: Some(REVIEW_PROMPT.into()),
        ..Default::default()
    };
    let (session, _, _, events) = c
        .start_stage_session_stream(ws, Stage::General, message, vec![], opts)
        .await?;
    let launched = c.launch_and_converse(session.id.clone()).await;
    drop(events);
    launched.map(|()| (session.id, "Review".into()))
}

/// The ended implement session's harness, else `effectiveHarnessKey` of the settings' default.
async fn fresh_harness(c: &RpcClient, implement: Option<&Session>) -> Option<Harness> {
    if let Some(s) = implement {
        return Some(s.harness);
    }
    let settings = c.get_bootstrap().await.ok()?.settings;
    Some(match settings.providers.default_harness.as_deref() {
        Some("opencode" | "ollama") => Harness::Opencode,
        Some("codex") => Harness::Codex,
        _ => Harness::Claude,
    })
}

impl ReviewTab {
    pub(super) fn open_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submit.is_some() {
            self.close_submit(cx);
            return;
        }
        let Some(review) = self.data(cx) else {
            return;
        };
        if model::undelivered(review) {
            return;
        }
        let verdict = model::default_verdict(model::unsent(review), self.agent_working(cx));
        let summary = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("Summary (optional)")
        });
        let events = cx.subscribe(&summary, |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter {
                secondary: true, ..
            } => this.send_submit(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        summary.update(cx, |s, cx| s.focus(window, cx));
        self.submit = Some(Submit {
            verdict,
            summary,
            sending: false,
            error: None,
            _events: events,
        });
        cx.notify();
    }

    /// A round in flight keeps the popover, so its error has somewhere to show.
    fn close_submit(&mut self, cx: &mut Context<Self>) {
        if self.submit.as_ref().is_some_and(|s| !s.sending) {
            self.submit = None;
            cx.notify();
        }
    }

    fn choose_verdict(&mut self, verdict: ReviewVerdict, cx: &mut Context<Self>) {
        let busy = self.agent_working(cx);
        if let Some(s) = self.submit.as_mut() {
            if !(verdict == ReviewVerdict::RequestChanges && busy) {
                s.verdict = verdict;
            }
        }
        cx.notify();
    }

    /// The popover closes only once the server took the round.
    fn send_submit(&mut self, cx: &mut Context<Self>) {
        let unsent = self.data(cx).map_or(0, model::unsent);
        let busy = self.agent_working(cx);
        let Some(s) = self.submit.as_mut() else {
            return;
        };
        let summary = s.summary.read(cx).value().trim().to_string();
        let blocked = s.verdict == ReviewVerdict::RequestChanges && busy;
        if s.sending || blocked || model::needs_summary(unsent, s.verdict, &summary) {
            return;
        }
        s.sending = true;
        s.error = None;
        let verdict = s.verdict;
        let req = SubmitReviewRequest {
            workstream_id: self.ws.clone(),
            verdict,
            summary: (!summary.is_empty()).then_some(summary),
        };
        cx.notify();
        self.call(
            move |c| async move { c.submit_review(req).await },
            move |this, result, cx| {
                match result {
                    Ok(result) => {
                        this.submit = None;
                        match (verdict, result.message) {
                            (ReviewVerdict::RequestChanges, Some(message)) => {
                                this.deliver(&result.round, message, cx)
                            }
                            (ReviewVerdict::Approve, _) => this.note(
                                "Approved · Nothing is pushed until you click Ship".into(),
                                cx,
                            ),
                            _ => this.note("Comments saved".into(), cx),
                        }
                    }
                    Err(e) => {
                        if let Some(s) = this.submit.as_mut() {
                            s.sending = false;
                            s.error = Some(e);
                        }
                    }
                }
                this.reread(cx);
            },
            cx,
        );
    }

    /// "Not delivered · Resend": the latest round again, or only its mark once the text went out.
    pub(super) fn resend(&mut self, cx: &mut Context<Self>) {
        let Some(round) = self.data(cx).and_then(|r| r.rounds.last()).cloned() else {
            return;
        };
        if let Some(message) = round.message.clone() {
            self.deliver(&round, message, cx);
        }
    }

    fn deliver(&mut self, round: &ReviewRound, message: String, cx: &mut Context<Self>) {
        let key = (self.ws.clone(), round.number);
        let sent = match cx.default_global::<Deliveries>().0.get(&key) {
            Some(Delivery::Sending) => return,
            Some(Delivery::Sent) => true,
            None => false,
        };
        let Some(client) = self.services.connection.read(cx).client() else {
            self.fail(
                &UiError {
                    code: "server_disconnected".into(),
                    message: "Not delivered: not connected to the Hyprlayer server.".into(),
                    remedy: None,
                },
                cx,
            );
            return;
        };
        cx.default_global::<Deliveries>()
            .0
            .insert(key.clone(), Delivery::Sending);
        cx.notify();
        let (ws, number, count) = (self.ws.clone(), round.number, round.comment_count as usize);
        let implement = self.implement(cx).cloned();
        let agent = self.agent_label(cx);
        // On the io thread, so closing the tab never drops a launch or skips the mark.
        let landed = self.services.io.spawn(async move {
            let session = if sent {
                None
            } else {
                match hand_over(&client, ws.clone(), implement, message).await {
                    Ok(session) => Some(session),
                    Err(e) => {
                        return Outcome {
                            session: None,
                            error: Some(e.into()),
                        }
                    }
                }
            };
            let error = client
                .mark_review_round_delivered(ws, number)
                .await
                .err()
                .map(UiError::from);
            Outcome { session, error }
        });
        cx.spawn(async move |this, cx| {
            let outcome = landed.await.unwrap_or(Outcome {
                session: None,
                error: Some(UiError {
                    code: "cancelled".into(),
                    message: "The call was cancelled.".into(),
                    remedy: None,
                }),
            });
            cx.update(|cx| {
                let deliveries = &mut cx.default_global::<Deliveries>().0;
                if outcome.error.is_some() && (sent || outcome.session.is_some()) {
                    deliveries.insert(key, Delivery::Sent);
                } else {
                    deliveries.remove(&key);
                }
                let _ = this.update(cx, |this, cx| {
                    if let Some((id, title)) = &outcome.session {
                        this.open_session(id, title, cx);
                    }
                    match &outcome.error {
                        None => this.note(
                            format!("{} sent to {agent}", model::plural(count, "comment")),
                            cx,
                        ),
                        Some(e) => this.fail(
                            &UiError {
                                message: format!(
                                    "Not delivered: {agent} didn't receive the review. {}",
                                    e.message
                                ),
                                ..e.clone()
                            },
                            cx,
                        ),
                    }
                    this.reread(cx);
                });
            });
        })
        .detach();
    }
}

impl Submit {
    pub fn dump(&self, tab: &ReviewTab, cx: &App) -> Value {
        let unsent = tab.data(cx).map_or(0, model::unsent);
        let summary = self.summary.read(cx).value().to_string();
        json!({
            "verdict": verdict_name(self.verdict),
            "summary": summary,
            "needsSummary": model::needs_summary(unsent, self.verdict, &summary),
            "sending": self.sending,
            "error": self.error.as_ref().map(|e| e.code.clone()),
        })
    }

    pub fn render(&self, tab: &ReviewTab, weak: &WeakEntity<ReviewTab>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let review = tab.data(cx);
        let unsent = review.map_or(0, model::unsent);
        let agent = tab.agent_label(cx);
        let busy = tab.agent_working(cx);
        let total = review.map_or(0, |r| r.files.files.len());
        let viewed = tab.viewed(cx).len();
        let summary = self.summary.read(cx).value().to_string();
        let needs = model::needs_summary(unsent, self.verdict, &summary);
        let blocked = self.verdict == ReviewVerdict::RequestChanges && busy;
        let options = [
            (
                ReviewVerdict::Comment,
                "Comment",
                format!("Keep your notes on the review. {agent} won't act on them."),
                false,
            ),
            (
                ReviewVerdict::RequestChanges,
                "Request changes",
                if busy {
                    format!("{agent} is still working")
                } else {
                    format!("Send your comments to {agent} as a fix task in this session. Files it touches go back to unviewed.")
                },
                busy,
            ),
            (
                ReviewVerdict::Approve,
                "Approve",
                "Mark the review done. Ship stays one click away; nothing is pushed yet.".into(),
                false,
            ),
        ];
        let radios = options.into_iter().map(|(v, label, detail, disabled)| {
            let on = v == self.verdict;
            let id = format!("review-verdict:{}", verdict_name(v));
            let (edge, panel, ink_dim) = (t.edge, t.panel_2, t.ink_dim);
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if on {
                        ink_dim.opacity(0.7)
                    } else {
                        gpui::transparent_black()
                    })
                    .when(on, |d| d.bg(panel))
                    .when(disabled, |d| d.opacity(0.5))
                    .when(!disabled, |d| {
                        d.cursor_pointer()
                            .hover(move |s| s.bg(edge.opacity(0.5)))
                            .on_click(act(weak, move |tab, _, cx| tab.choose_verdict(v, cx)))
                    })
                    .child(
                        div()
                            .mt(px(2.))
                            .flex_none()
                            .size(px(14.))
                            .rounded_full()
                            .border_color(if on { t.ink } else { t.ink_4 })
                            .map(|d| if on { d.border_4() } else { d.border_1() }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().typed(Type::Ui).text_color(t.ink).child(label))
                            .child(div().typed(Type::Meta).text_color(t.ink_dim).child(detail)),
                    ),
            )
        });
        let primary = match self.verdict {
            ReviewVerdict::RequestChanges if unsent > 0 => {
                format!("Send {} to {agent}", model::plural(unsent, "comment"))
            }
            ReviewVerdict::RequestChanges => "Request changes".into(),
            ReviewVerdict::Approve => "Approve".into(),
            ReviewVerdict::Comment => "Save comments".into(),
        };
        let close = weak.clone();
        tracked(
            "review-submit-popover",
            div()
                .id("review-submit-popover")
                .absolute()
                .top(px(48.))
                .right(px(16.))
                .w(px(380.))
                .p(px(12.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow_md()
                .flex()
                .flex_col()
                .gap(px(12.))
                .on_action(move |_: &Escape, _, cx| {
                    let _ = close.update(cx, |tab, cx| tab.close_submit(cx));
                })
                .when(unsent > 0, |d| {
                    d.child(div().typed(Type::Ui).text_color(t.ink_2).child(format!(
                        "{} {} waiting for a verdict.",
                        model::plural(unsent, "comment"),
                        if unsent == 1 { "is" } else { "are" }
                    )))
                })
                .child(tracked(
                    "review-summary",
                    div()
                        .relative()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.surface)
                        .px(px(10.))
                        .py(px(6.))
                        .typed(Type::Body)
                        .child(
                            Textarea::new(&self.summary)
                                .appearance(false)
                                .bordered(false),
                        ),
                ))
                .child(div().flex().flex_col().gap(px(4.)).children(radios))
                .children(self.error.as_ref().map(|e| {
                    div()
                        .typed(Type::UiSm)
                        .text_color(t.bad_ink)
                        .child(e.message.clone())
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(format!("{viewed} / {total} viewed")),
                        )
                        .child(tracked(
                            "review-submit-cancel",
                            Button::new("review-submit-cancel")
                                .relative()
                                .small()
                                .outline()
                                .label("Cancel")
                                .disabled(self.sending)
                                .on_click(act(weak, |tab, _, cx| tab.close_submit(cx))),
                        ))
                        .child(tracked(
                            "review-submit-send",
                            Button::new("review-submit-send")
                                .relative()
                                .small()
                                .primary()
                                .label(primary)
                                .disabled(needs || blocked || self.sending)
                                .loading(self.sending)
                                .on_click(act(weak, |tab, _, cx| tab.send_submit(cx))),
                        )),
                ),
        )
        .into_any_element()
    }
}
