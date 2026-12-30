//! `SubmitReviewPopover`: a verdict and an optional summary, closed only once the round is in.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window, div,
};
use gpui_component::Disableable as _;
use gpui_component::button::Button;
use hyprlayer_core::runtime::reviews::SubmitReviewRequest;
use hyprlayer_models::review::ReviewVerdict;
use hyprlayer_ui::button::{Look, Scale, small as small_button, web_button_state};
use hyprlayer_ui::input::{Escape, InputEvent, Textarea, TextareaState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::ReviewTab;
use super::keyboard::Did;
use super::model;
use super::slots::act;
use crate::error::UiError;
use crate::format::harness_label;

pub struct Submit {
    verdict: ReviewVerdict,
    chosen: bool,
    pub(super) summary: Entity<TextareaState>,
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

impl ReviewTab {
    pub(super) fn open_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Did {
        if self.submit.is_some() {
            self.close_submit(window, cx);
            return Did::Acted;
        }
        let Some(review) = self.data(cx) else {
            return Did::Refused("The review is still loading");
        };
        if model::undelivered(review) {
            return Did::Refused("Your last round isn't delivered yet");
        }
        let verdict = model::default_verdict(
            model::unsent(review) + self.unposted(cx),
            self.agent_working(cx),
        );
        if let Some(mut kept) = self.kept.take() {
            if !kept.chosen {
                kept.verdict = verdict;
            }
            kept.summary.update(cx, |s, cx| s.focus(window, cx));
            self.submit = Some(kept);
            cx.notify();
            return Did::Acted;
        }
        let submit = self.make_submit(verdict, String::new(), window, cx);
        submit.summary.update(cx, |s, cx| s.focus(window, cx));
        self.submit = Some(submit);
        cx.notify();
        Did::Acted
    }

    pub(super) fn make_submit(
        &self,
        verdict: ReviewVerdict,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Submit {
        let summary = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("Summary (optional)")
                .default_value(text)
        });
        let events = cx.subscribe(&summary, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.save_drafts(cx);
                cx.notify();
            }
        });
        Submit {
            verdict,
            chosen: false,
            summary,
            sending: false,
            error: None,
            _events: events,
        }
    }

    pub(super) fn close_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keys.focus.focus(window, cx);
        if self.submit.as_ref().is_some_and(|s| !s.sending) {
            self.kept = self
                .submit
                .take()
                .filter(|s| !s.summary.read(cx).value().trim().is_empty());
            self.save_drafts(cx);
            cx.notify();
        }
    }

    pub(super) fn step_verdict(&mut self, forward: bool, cx: &mut Context<Self>) -> Did {
        let Some(at) = self.submit.as_ref().map(|s| s.verdict) else {
            return Did::Passed;
        };
        let busy = self.agent_working(cx);
        let open: Vec<ReviewVerdict> = [
            ReviewVerdict::Comment,
            ReviewVerdict::RequestChanges,
            ReviewVerdict::Approve,
        ]
        .into_iter()
        .filter(|v| *v != ReviewVerdict::RequestChanges || !busy)
        .collect();
        let n = open.len();
        let to = match (open.iter().position(|v| *v == at), forward) {
            (Some(ix), true) => (ix + 1) % n,
            (Some(ix), false) => (ix + n - 1) % n,
            (None, _) => 0,
        };
        self.choose_verdict(open[to], cx);
        Did::Acted
    }

    fn choose_verdict(&mut self, verdict: ReviewVerdict, cx: &mut Context<Self>) {
        let blocked = verdict == ReviewVerdict::RequestChanges && self.agent_working(cx);
        if let Some(s) = self.submit.as_mut().filter(|_| !blocked) {
            s.verdict = verdict;
            s.chosen = true;
        }
        cx.notify();
    }

    /// The popover closes only once the server took the round.
    pub(super) fn send_submit(&mut self, cx: &mut Context<Self>) {
        let unsent = self.data(cx).map_or(0, model::unsent);
        let busy = self.agent_working(cx);
        let waiting = self.unposted(cx) > 0;
        let Some(s) = self.submit.as_mut() else {
            return;
        };
        let summary = s.summary.read(cx).value().trim().to_string();
        let blocked = s.verdict == ReviewVerdict::RequestChanges && busy;
        if s.sending || waiting || blocked || model::needs_summary(unsent, s.verdict, &summary) {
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
                        this.kept = None;
                        this.save_drafts_now(cx);
                        match (verdict, result.message) {
                            (ReviewVerdict::RequestChanges, Some(message)) => {
                                this.deliver(&result.round, message, false, cx)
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
}

impl Submit {
    pub fn summary(&self, cx: &App) -> String {
        self.summary.read(cx).value().to_string()
    }

    pub fn dump(&self, tab: &ReviewTab, cx: &App) -> Value {
        let unsent = tab.data(cx).map_or(0, model::unsent);
        let summary = self.summary.read(cx).value().to_string();
        let open = tab.open_composers(cx);
        let mut dump = json!({
            "verdict": verdict_name(self.verdict),
            "summary": summary,
            "needsSummary": model::needs_summary(unsent, self.verdict, &summary),
            "sending": self.sending,
            "waiting": tab.waiting(cx),
            "error": self.error.as_ref().map(|e| e.code.clone()),
        });
        if open > 0
            && let Some(fields) = dump.as_object_mut()
        {
            fields.insert("openComposers".into(), open.into());
        }
        dump
    }

    pub fn render(&self, tab: &ReviewTab, weak: &WeakEntity<ReviewTab>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let review = tab.data(cx);
        let unsent = review.map_or(0, model::unsent);
        let agent = tab.agent_label(cx);
        let the_agent = harness_label(tab.implement(cx).map(|s| s.harness));
        let busy = tab.agent_working(cx);
        let total = review.map_or(0, |r| r.files.files.len());
        let viewed = tab.viewed(cx).len();
        let summary = self.summary.read(cx).value().to_string();
        let needs = model::needs_summary(unsent, self.verdict, &summary);
        let blocked = self.verdict == ReviewVerdict::RequestChanges && busy;
        let waiting = tab.waiting(cx);
        let open_note = match tab.open_composers(cx) {
            0 => None,
            1 => Some("1 comment box is still open. It stays here and won't be sent.".into()),
            n => Some(format!(
                "{n} comment boxes are still open. They stay here and won't be sent."
            )),
        };
        let options = [
            (
                ReviewVerdict::Comment,
                "Comment",
                format!("Keep your notes on the review. {the_agent} won't act on them."),
                false,
            ),
            (
                ReviewVerdict::RequestChanges,
                "Request changes",
                if busy {
                    format!("{the_agent} is still working")
                } else {
                    format!(
                        "Send your comments to {agent} as a fix task in this session. Files it touches go back to unviewed."
                    )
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
                    .gap(zpx(10.))
                    .px(zpx(10.))
                    .py(zpx(8.))
                    .rounded(zpx(4.))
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
                            .mt(zpx(2.))
                            .flex_none()
                            .size(zpx(14.))
                            .rounded_full()
                            .border_color(if on { t.ink } else { t.ink_4 })
                            .map(|d| if on { d.border_4() } else { d.border_1() }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .typed(Type::Ui)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.ink)
                                    .child(label),
                            )
                            .child(div().typed(Type::Meta).text_color(t.ink_dim).child(detail)),
                    ),
            )
        });
        let primary = match self.verdict {
            ReviewVerdict::RequestChanges if unsent > 0 => {
                format!(
                    "Send {} to {agent}",
                    crate::format::plural(unsent, "comment")
                )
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
                .w(zpx(380.))
                .p(zpx(12.))
                .rounded(zpx(6.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow_md()
                .flex()
                .flex_col()
                .gap(zpx(12.))
                .on_action(move |_: &Escape, window, cx| {
                    let _ = close.update(cx, |tab, cx| {
                        hyprlayer_ui::keys::spend(cx);
                        tab.close_submit(window, cx)
                    });
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(zpx(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .typed(Type::Ui)
                                .text_color(t.ink_2)
                                .when(unsent > 0, |d| {
                                    d.child(format!(
                                        "{} {} waiting for a verdict.",
                                        crate::format::plural(unsent, "comment"),
                                        if unsent == 1 { "is" } else { "are" }
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .typed(Type::Meta)
                                .tabular()
                                .text_color(t.ink_dim)
                                .child(format!("{viewed} / {total} viewed")),
                        ),
                )
                .child(tracked(
                    "review-summary",
                    div()
                        .relative()
                        .rounded(zpx(4.))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.surface)
                        .px(zpx(10.))
                        .py(zpx(6.))
                        .child(
                            Textarea::new(&self.summary)
                                .appearance(false)
                                .bordered(false)
                                .typed(Type::Body),
                        ),
                ))
                .child(div().flex().flex_col().gap(zpx(4.)).children(radios))
                .children(open_note.map(|note| {
                    tracked(
                        "review-submit-open-composers",
                        div()
                            .relative()
                            .typed(Type::Body)
                            .text_color(t.ink_2)
                            .child(note),
                    )
                }))
                .children(waiting.clone().map(|why| {
                    tracked(
                        "review-submit-waiting",
                        div()
                            .relative()
                            .typed(Type::Body)
                            .text_color(t.ink_2)
                            .child(why),
                    )
                }))
                .children(self.error.as_ref().map(|e| {
                    div()
                        .typed(Type::Body)
                        .text_color(t.bad_ink)
                        .child(e.message.clone())
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(zpx(8.))
                        .child(tracked(
                            "review-submit-cancel",
                            small_button(Button::new("review-submit-cancel"), "Cancel")
                                .relative()
                                .outline()
                                .disabled(self.sending)
                                .on_click(act(weak, |tab, window, cx| {
                                    tab.close_submit(window, cx)
                                })),
                        ))
                        .child(tracked(
                            "review-submit-send",
                            web_button_state(
                                "review-submit-send",
                                primary,
                                Look::Primary,
                                Scale::Sm,
                                self.sending,
                                needs || blocked || waiting.is_some(),
                                cx,
                            )
                            .when(
                                !(needs || blocked || waiting.is_some() || self.sending),
                                |b| b.on_click(act(weak, |tab, _, cx| tab.send_submit(cx))),
                            ),
                        )),
                ),
        )
        .into_any_element()
    }
}
