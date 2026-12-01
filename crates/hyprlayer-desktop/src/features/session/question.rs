//! `QuestionPrompt.tsx`: the agent's questions one step at a time, each answered by its options,
//! an "Other…" answer, or both for a multi-select; Skip answers nothing.

use std::collections::{BTreeMap, HashMap};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::{Disableable as _, Sizable as _};
use hyprlayer_client::session::transcript::PendingQuestion;
use hyprlayer_core::models::QuestionAnswers;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::model::SessionModel;

pub struct Question {
    model: Entity<SessionModel>,
    pending: PendingQuestion,
    step: usize,
    selections: HashMap<String, Vec<String>>,
    /// An open "Other…" answer per question.
    other: HashMap<String, Entity<InputState>>,
    submitted: bool,
}

impl Question {
    pub fn new(model: Entity<SessionModel>, pending: PendingQuestion) -> Self {
        Self {
            model,
            pending,
            step: 0,
            selections: HashMap::new(),
            other: HashMap::new(),
            submitted: false,
        }
    }

    pub fn request_id(&self) -> &str {
        &self.pending.request_id
    }

    pub fn dump(&self, cx: &gpui::App) -> Value {
        json!({
            "requestId": self.pending.request_id,
            "step": self.step,
            "questions": self.pending.questions.len(),
            "answers": self.answers(cx).0,
            "submitted": self.submitted,
        })
    }

    /// `buildQuestionAnswers`: each question's picks, then its own answer, joined.
    fn answers(&self, cx: &gpui::App) -> QuestionAnswers {
        let mut answers = BTreeMap::new();
        for q in &self.pending.questions {
            let mut picks = self
                .selections
                .get(&q.question)
                .cloned()
                .unwrap_or_default();
            if let Some(other) = self.other.get(&q.question) {
                let text = other.read(cx).value().trim().to_string();
                if !text.is_empty() {
                    picks.push(text);
                }
            }
            if !picks.is_empty() {
                answers.insert(q.question.clone(), picks.join(", "));
            }
        }
        QuestionAnswers(answers)
    }

    fn send(&mut self, answers: QuestionAnswers, cx: &mut Context<Self>) {
        if self.submitted {
            return;
        }
        self.submitted = true;
        let rid = self.pending.request_id.clone();
        self.model
            .update(cx, |m, cx| m.answer_question(&rid, answers, cx));
        cx.notify();
    }

    fn answered(&self, question: &str, cx: &gpui::App) -> bool {
        self.selections.get(question).is_some_and(|s| !s.is_empty())
            || self
                .other
                .get(question)
                .is_some_and(|o| !o.read(cx).value().trim().is_empty())
    }

    fn toggle(&mut self, label: &str, cx: &mut Context<Self>) {
        let Some(q) = self.pending.questions.get(self.step) else {
            return;
        };
        let picks = self.selections.entry(q.question.clone()).or_default();
        if q.multi_select {
            match picks.iter().position(|l| l == label) {
                Some(at) => {
                    picks.remove(at);
                }
                None => picks.push(label.to_string()),
            }
        } else {
            *picks = vec![label.to_string()];
            self.other.remove(&q.question);
        }
        cx.notify();
    }

    fn toggle_other(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(q) = self.pending.questions.get(self.step) else {
            return;
        };
        let key = q.question.clone();
        if self.other.remove(&key).is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Type your answer…"));
            input.update(cx, |s, cx| s.focus(window, cx));
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            self.other.insert(key.clone(), input);
            if !q.multi_select {
                self.selections.insert(key, Vec::new());
            }
        }
        cx.notify();
    }

    fn advance(&mut self, cx: &mut Context<Self>) {
        let Some(q) = self.pending.questions.get(self.step) else {
            return;
        };
        if !self.answered(&q.question, cx) {
            return;
        }
        if self.step + 1 == self.pending.questions.len() {
            let answers = self.answers(cx);
            self.send(answers, cx);
        } else {
            self.step += 1;
            cx.notify();
        }
    }
}

impl Render for Question {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let rid = self.pending.request_id.clone();
        let id = |suffix: &str| format!("question:{rid}:{suffix}");
        let card = div()
            .mb(zpx(8.))
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .rounded(zpx(10.))
            .border_1()
            .border_color(t.warn.opacity(0.4))
            .bg(t.warn.opacity(0.06))
            .p(zpx(14.))
            .typed(Type::Body);
        let total = self.pending.questions.len();
        let Some(q) = self.pending.questions.get(self.step).cloned() else {
            let skip = id("skip");
            return card
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_color(t.ink_dim)
                        .child("The agent asked a question that couldn’t be displayed."),
                )
                .child(tracked(
                    skip.clone(),
                    Button::new(SharedString::from(skip))
                        .relative()
                        .label("Dismiss")
                        .small()
                        .disabled(self.submitted)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.send(QuestionAnswers::default(), cx)),
                        ),
                ));
        };
        let chosen = self
            .selections
            .get(&q.question)
            .cloned()
            .unwrap_or_default();
        let other = self.other.get(&q.question).cloned();
        let answered = self.answered(&q.question, cx);
        let last = self.step + 1 == total;
        let mark = |on: bool| {
            let mut m = div()
                .mt(zpx(2.))
                .size(zpx(16.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(if on { t.accent } else { t.line_strong });
            m = if q.multi_select {
                m.rounded(zpx(4.))
            } else {
                m.rounded_full()
            };
            if on {
                m = m
                    .bg(t.accent)
                    .child(icon(Key::Check, Size::Xs).text_color(t.accent_ink));
            }
            m
        };
        let options = q.options.iter().enumerate().map(|(i, opt)| {
            let selected = chosen.contains(&opt.label);
            let option_id = id(&format!("option:{i}"));
            let label = opt.label.clone();
            tracked(
                option_id.clone(),
                div()
                    .id(SharedString::from(option_id))
                    .relative()
                    .flex()
                    .items_start()
                    .gap(zpx(10.))
                    .rounded(zpx(6.))
                    .border_1()
                    .border_color(if selected { t.accent } else { t.edge })
                    .bg(if selected {
                        t.accent.opacity(0.15)
                    } else {
                        t.panel_2
                    })
                    .px(zpx(12.))
                    .py(zpx(8.))
                    .cursor_pointer()
                    .when(!self.submitted, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| this.toggle(&label, cx)))
                    })
                    .child(mark(selected))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_color(t.ink).child(opt.label.clone()))
                            .when(!opt.description.is_empty(), |el| {
                                el.child(
                                    div()
                                        .typed(Type::Ui)
                                        .text_color(t.ink_dim)
                                        .child(opt.description.clone()),
                                )
                            }),
                    ),
            )
        });
        let other_id = id("other");
        let other_row = tracked(
            other_id.clone(),
            div()
                .id(SharedString::from(other_id))
                .relative()
                .flex()
                .items_center()
                .gap(zpx(10.))
                .rounded(zpx(6.))
                .border_1()
                .border_color(if other.is_some() { t.accent } else { t.edge })
                .bg(if other.is_some() {
                    t.accent.opacity(0.15)
                } else {
                    t.panel_2
                })
                .px(zpx(12.))
                .py(zpx(8.))
                .child(
                    div()
                        .id(SharedString::from(id("other:toggle")))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_other(window, cx)))
                        .child(mark(other.is_some())),
                )
                .child(match other {
                    Some(input) => div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&input).appearance(false).small())
                        .into_any_element(),
                    None => div()
                        .id(SharedString::from(id("other:label")))
                        .flex_1()
                        .cursor_pointer()
                        .text_color(t.ink)
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_other(window, cx)))
                        .child("Other…")
                        .into_any_element(),
                }),
        );
        let (submit, skip, back) = (id("submit"), id("skip"), id("back"));
        card.child(
            div()
                .flex()
                .items_center()
                .gap(zpx(8.))
                .text_color(t.warn)
                .child(icon(Key::Question, Size::Md))
                .child(div().text_color(t.ink).child("The agent is asking"))
                .when(total > 1, |el| {
                    el.child(
                        div()
                            .ml_auto()
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(format!("{} of {total}", self.step + 1)),
                    )
                }),
        )
        .when(!q.header.is_empty(), |el| {
            el.child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(q.header.to_uppercase()),
            )
        })
        .child(div().text_color(t.ink).child(q.question.clone()))
        .when(q.multi_select, |el| {
            el.child(
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Select all that apply."),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(zpx(6.))
                .children(options)
                .child(other_row),
        )
        .child(
            div()
                .mt(zpx(4.))
                .flex()
                .items_center()
                .gap(zpx(8.))
                .when(self.step > 0, |el| {
                    el.child(tracked(
                        back.clone(),
                        Button::new(SharedString::from(back))
                            .relative()
                            .label("Back")
                            .small()
                            .disabled(self.submitted)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.step = this.step.saturating_sub(1);
                                cx.notify();
                            })),
                    ))
                })
                .child(tracked(
                    submit.clone(),
                    Button::new(SharedString::from(submit))
                        .relative()
                        .label(match (last, total > 1) {
                            (false, _) => "Next",
                            (true, true) => "Submit answers",
                            (true, false) => "Submit answer",
                        })
                        .primary()
                        .small()
                        .disabled(!answered || self.submitted)
                        .on_click(cx.listener(|this, _, _, cx| this.advance(cx))),
                ))
                .child(tracked(
                    skip.clone(),
                    Button::new(SharedString::from(skip))
                        .relative()
                        .label("Skip")
                        .small()
                        .disabled(self.submitted)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.send(QuestionAnswers::default(), cx)),
                        ),
                )),
        )
    }
}
