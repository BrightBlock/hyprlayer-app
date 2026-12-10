//! `QuestionPrompt.tsx`: the agent's questions one step at a time, each answered by its options,
//! an "Other…" answer, or both for a multi-select; Skip answers nothing.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::Sizable as _;
use hyprlayer_client::session::transcript::PendingQuestion;
use hyprlayer_core::models::{Question as Asked, QuestionAnswers};
use hyprlayer_ui::button::{web_button, Look, Scale};
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::markdown;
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
    /// Each question's text and option descriptions, parsed once as Markdown.
    prose: markdown::Store,
    submitted: bool,
}

impl Question {
    pub fn new(model: Entity<SessionModel>, pending: PendingQuestion, cx: &mut App) -> Self {
        let prose = prose_sources(&pending.questions).into_iter().fold(
            markdown::Store::default(),
            |mut store, (key, text)| {
                store.sync(&key, &text, cx);
                store
            },
        );
        Self {
            model,
            pending,
            step: 0,
            selections: HashMap::new(),
            other: HashMap::new(),
            prose,
            submitted: false,
        }
    }

    /// The parsed Markdown for `key`, at `ty`; unselectable inside an option, whose click picks it.
    fn prose_view(&self, key: &str, text: &str, ty: Type, selectable: bool, cx: &App) -> gpui::Div {
        let view = self.prose.get(key).map(|state| {
            markdown::view_typed(state, ty, cx)
                .selectable(selectable)
                .mt(-markdown::lead(text))
        });
        // A column, so the view's pull-up shortens the block instead of collapsing through it.
        div().w_full().min_w_0().flex().flex_col().children(view)
    }

    pub fn request_id(&self) -> &str {
        &self.pending.request_id
    }

    #[cfg(test)]
    pub(crate) fn open_other_for_test(
        &mut self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        self.toggle_other(window, cx);
        let key = &self.pending.questions[self.step].question;
        let input = self.other.get(key).expect("other input opened").clone();
        input.update(cx, |s, cx| {
            s.set_value(value, window, cx);
            s.focus(window, cx);
        });
        input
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
        let answers = (self.pending.questions.iter())
            .filter_map(|q| {
                let own = (self.other.get(&q.question))
                    .map(|other| other.read(cx).value().trim().to_string())
                    .filter(|text| !text.is_empty());
                let picked = self.selections.get(&q.question).into_iter().flatten();
                let picks: Vec<String> = picked.cloned().chain(own).collect();
                (!picks.is_empty()).then(|| (q.question.clone(), picks.join(", ")))
            })
            .collect();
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
            cx.subscribe(&input, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    this.advance(cx);
                }
            })
            .detach();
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
        if self.submitted || !self.answered(&q.question, cx) {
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
            .rounded(zpx(5.))
            .border_1()
            .border_color(t.tints.q_card_border)
            .bg(t.tints.q_card_bg)
            .p(zpx(14.))
            .shadow(elevation::card(cx))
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
                    action(
                        skip,
                        "Dismiss",
                        Look::Ghost,
                        self.submitted,
                        cx,
                        |this, cx| this.send(QuestionAnswers::default(), cx),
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
                .border_color(if on { t.accent } else { t.tints.radio_border });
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
                    .rounded(zpx(3.))
                    .border_1()
                    .border_color(if selected { t.accent } else { t.edge })
                    .bg(if selected {
                        t.accent.opacity(0.15)
                    } else {
                        t.panel_2
                    })
                    .px(zpx(12.))
                    .py(zpx(8.))
                    .when(!selected, |el| el.hover(move |s| s.bg(t.edge.opacity(0.5))))
                    .when(self.submitted, |el| el.opacity(0.5))
                    .when(!self.submitted, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(&label, cx)))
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
                                    self.prose_view(
                                        &option_key(self.step, i),
                                        &opt.description,
                                        Type::Ui,
                                        false,
                                        cx,
                                    )
                                    .mt(zpx(2.))
                                    .text_color(t.ink_dim),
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
                .rounded(zpx(3.))
                .border_1()
                .border_color(if other.is_some() { t.accent } else { t.edge })
                .bg(if other.is_some() {
                    t.accent.opacity(0.15)
                } else {
                    t.panel_2
                })
                .px(zpx(12.))
                .py(zpx(8.))
                .when(other.is_none(), |el| {
                    el.hover(move |s| s.bg(t.edge.opacity(0.5)))
                })
                .when(self.submitted, |el| el.opacity(0.5))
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
                        .child(
                            Input::new(&input)
                                .appearance(false)
                                .placeholder_alpha(1.0)
                                .small(),
                        )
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
                .mb(zpx(10.))
                .flex()
                .items_center()
                .gap(zpx(8.))
                .text_color(t.tints.q_label)
                .child(icon(Key::Question, Size::Md).text_color(t.warn))
                .child(
                    div()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child("The agent is asking"),
                )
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
                    .mb(zpx(4.))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(q.header.to_uppercase()),
            )
        })
        .child(
            self.prose_view(&question_key(self.step), &q.question, Type::Body, true, cx)
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(t.ink),
        )
        .when(q.multi_select, |el| {
            el.child(
                div()
                    .mt(zpx(2.))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Select all that apply."),
            )
        })
        .child(
            div()
                .mt(zpx(8.))
                .flex()
                .flex_col()
                .gap(zpx(6.))
                .children(options)
                .child(other_row),
        )
        .child(
            div()
                .mt(zpx(12.))
                .flex()
                .items_center()
                .gap(zpx(8.))
                .when(self.step > 0, |el| {
                    el.child(tracked(
                        back.clone(),
                        action(back, "Back", Look::Ghost, self.submitted, cx, |this, cx| {
                            this.step = this.step.saturating_sub(1);
                            cx.notify();
                        }),
                    ))
                })
                .child(tracked(
                    submit.clone(),
                    action(
                        submit,
                        match (last, total > 1) {
                            (false, _) => "Next",
                            (true, true) => "Submit answers",
                            (true, false) => "Submit answer",
                        },
                        Look::Primary,
                        !answered || self.submitted,
                        cx,
                        |this, cx| this.advance(cx),
                    ),
                ))
                .child(tracked(
                    skip.clone(),
                    action(skip, "Skip", Look::Ghost, self.submitted, cx, |this, cx| {
                        this.send(QuestionAnswers::default(), cx)
                    }),
                )),
        )
    }
}

fn question_key(step: usize) -> String {
    format!("q{step}")
}

fn option_key(step: usize, option: usize) -> String {
    format!("q{step}:o{option}")
}

/// Every question's text and non-empty option descriptions, keyed for the prose store, as
/// Markdown that keeps the agent's line breaks.
fn prose_sources(questions: &[Asked]) -> Vec<(String, String)> {
    questions
        .iter()
        .enumerate()
        .flat_map(|(step, q)| {
            let options = (q.options.iter().enumerate())
                .filter(|(_, opt)| !opt.description.is_empty())
                .map(move |(i, opt)| {
                    (option_key(step, i), markdown::keep_breaks(&opt.description))
                });
            std::iter::once((question_key(step), markdown::keep_breaks(&q.question))).chain(options)
        })
        .collect()
}

/// `<Button disabled>`: dimmed, and it takes no click.
fn action(
    id: String,
    label: &'static str,
    look: Look,
    disabled: bool,
    cx: &mut Context<Question>,
    on_click: impl Fn(&mut Question, &mut Context<Question>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let handler = cx.listener(move |this, _: &gpui::ClickEvent, _, cx| on_click(this, cx));
    let button = web_button(id, label, look, Scale::Md, cx);
    if disabled {
        button.opacity(0.5).cursor_not_allowed()
    } else {
        button.on_click(handler)
    }
}

#[cfg(test)]
mod tests {
    use hyprlayer_core::models::QuestionOption;

    use super::*;

    #[test]
    fn prose_keeps_markdown_and_line_breaks() {
        let questions = vec![Asked {
            question: "Which **plan**?\n- one\n- two\n\n```\ncode\n```".into(),
            header: String::new(),
            multi_select: false,
            options: vec![
                QuestionOption {
                    label: "A".into(),
                    description: "First line\nsecond `line`".into(),
                },
                QuestionOption {
                    label: "B".into(),
                    description: String::new(),
                },
            ],
        }];
        assert_eq!(
            prose_sources(&questions),
            vec![
                (
                    "q0".to_string(),
                    "Which **plan**?  \n- one  \n- two  \n\n```\ncode\n```".to_string()
                ),
                (
                    "q0:o0".to_string(),
                    "First line  \nsecond `line`  ".to_string()
                ),
            ]
        );
    }
}
