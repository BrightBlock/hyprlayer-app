//! `ReviewChecklist.tsx`: the Review step's body, files viewed, the fix round's progress and the
//! way into the review.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_models::review::{ReviewCommentState, ReviewStatus, ReviewVerdict};
use hyprlayer_models::Harness;
use hyprlayer_ui::fonts;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::flow::harness_label;
use super::lifecycle::{Act, LifecycleSteps};
use super::seams::Seams;
use super::widgets::{self, Btn};
use crate::features::plan::doc::basename;

pub fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

#[derive(Clone, Debug)]
pub struct ChangedFile {
    pub path: String,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Clone, Debug)]
pub struct Summary {
    pub total: usize,
    pub viewed_count: usize,
    /// Comment rounds also take a number, so the pass count comes from delivered requests.
    pub round: Option<usize>,
    pub requested: bool,
    /// The newest round, a request never delivered: its number, message and comment count.
    pub undelivered: Option<(u32, Option<String>, usize)>,
    pub changed: Vec<ChangedFile>,
    pub untouched_viewed: usize,
    pub sent: usize,
    pub addressed: usize,
    pub notes: usize,
    pub open_notes: usize,
}

pub fn summarize(review: &ReviewView) -> Summary {
    let files = &review.files.files;
    let viewed: HashSet<&str> = review.viewed.iter().map(String::as_str).collect();
    let touched: HashSet<&str> = review
        .changed_since_round
        .iter()
        .map(String::as_str)
        .collect();
    let requests: Vec<_> = review
        .rounds
        .iter()
        .filter(|r| r.verdict == ReviewVerdict::RequestChanges)
        .collect();
    let delivered: Vec<_> = requests.iter().filter(|r| r.delivered).collect();
    let last_sent = delivered.last();
    let sent: Vec<_> = last_sent.map_or_else(Vec::new, |round| {
        review
            .comments
            .iter()
            .filter(|c| c.state == ReviewCommentState::Sent && c.round == Some(round.number))
            .collect()
    });
    Summary {
        total: files.len(),
        viewed_count: files
            .iter()
            .filter(|f| viewed.contains(f.path.as_str()))
            .count(),
        round: last_sent.map(|_| delivered.len() + 1),
        requested: !requests.is_empty(),
        undelivered: review
            .rounds
            .last()
            .filter(|r| r.verdict == ReviewVerdict::RequestChanges && !r.delivered)
            .map(|r| (r.number, r.message.clone(), r.comment_count as usize)),
        changed: files
            .iter()
            .filter(|f| touched.contains(f.path.as_str()))
            .map(|f| ChangedFile {
                path: f.path.clone(),
                additions: f.additions,
                deletions: f.deletions,
            })
            .collect(),
        untouched_viewed: files
            .iter()
            .filter(|f| viewed.contains(f.path.as_str()) && !touched.contains(f.path.as_str()))
            .count(),
        sent: sent.len(),
        addressed: sent.iter().filter(|c| c.addressed).count(),
        notes: review.notes.len(),
        open_notes: review.notes.iter().filter(|n| !n.resolved).count(),
    }
}

pub fn review_status_label(review: &ReviewView, s: &Summary) -> String {
    match (review.status, s.round) {
        (ReviewStatus::Approved, _) => "Approved".into(),
        (_, Some(round)) => format!("Round {round}"),
        (_, None) => format!("{} / {} viewed", s.viewed_count, s.total),
    }
}

/// `ReviewStepBody` as data.
#[derive(Clone, Debug)]
pub struct Body {
    pub viewed: f32,
    pub resend: Option<Btn<Act>>,
    pub comments: Option<(usize, usize)>,
    pub notes: Option<String>,
    pub changed: Vec<(ChangedFile, Btn<Act>)>,
    pub untouched: Option<String>,
    pub files: String,
    pub additions: u32,
    pub deletions: u32,
    pub review: Option<Btn<Act>>,
}

impl Body {
    pub fn buttons(&self) -> impl Iterator<Item = &Btn<Act>> {
        self.resend
            .iter()
            .chain(self.changed.iter().map(|(_, b)| b))
            .chain(self.review.iter())
    }
}

/// `implement` is the newest implement session's harness, whose notes these are; `delivering`
/// holds Resend while a round goes out.
pub fn body(
    review: &ReviewView,
    s: &Summary,
    implement: Option<Harness>,
    delivering: bool,
    seams: &Seams,
) -> Body {
    let open_review = seams.open_review.is_some();
    let in_round = s.round.is_some();
    let updated = in_round && !s.changed.is_empty();
    Body {
        viewed: match s.total {
            0 => 0.0,
            total => s.viewed_count as f32 / total as f32,
        },
        resend: s.undelivered.as_ref().map(|(round, message, comments)| {
            let act = Act::Resend(*round, message.clone().unwrap_or_default(), *comments);
            Btn::new("review-resend", "Not delivered · Resend", act)
                .enabled(seams.resend.is_some() && message.is_some())
                .busy(delivering)
        }),
        comments: in_round.then_some((s.addressed, s.sent)),
        notes: (s.notes > 0).then(|| {
            format!(
                "{} from {} · {} unresolved",
                plural(s.notes, "note"),
                harness_label(implement),
                s.open_notes
            )
        }),
        changed: match in_round {
            false => Vec::new(),
            true => s
                .changed
                .iter()
                .map(|f| {
                    let act = Act::Review(Some(f.path.clone()));
                    let row = Btn::new(format!("review-file:{}", f.path), basename(&f.path), act)
                        .enabled(open_review);
                    (f.clone(), row)
                })
                .collect(),
        },
        untouched: (in_round && s.untouched_viewed > 0).then(|| {
            format!(
                "{} untouched, still viewed",
                plural(s.untouched_viewed, "file")
            )
        }),
        files: format!("{} changed", plural(s.total, "file")),
        additions: review.files.additions,
        deletions: review.files.deletions,
        review: (review.status != ReviewStatus::Approved).then(|| {
            let (label, file) = match updated {
                true => (
                    format!("Review {}", plural(s.changed.len(), "updated file")),
                    s.changed.first().map(|f| f.path.clone()),
                ),
                false => ("Review changes".to_string(), None),
            };
            Btn::new("review-changes", label, Act::Review(file))
                .primary()
                .enabled(open_review)
        }),
    }
}

fn diff(additions: u32, deletions: u32, cx: &Context<LifecycleSteps>) -> gpui::Div {
    let t = tokens(cx);
    div()
        .flex()
        .gap(zpx(4.0))
        .tabular()
        .child(div().text_color(t.diff_add).child(format!("+{additions}")))
        .child(div().text_color(t.diff_del).child(format!("−{deletions}")))
}

pub fn render(body: &Body, cx: &mut Context<LifecycleSteps>) -> Vec<AnyElement> {
    let t = tokens(cx);
    let progress = tracked("review-progress", div().relative())
        .h(zpx(4.0))
        .w_full()
        .rounded(zpx(3.0))
        .bg(t.panel_2)
        .child(
            div()
                .h_full()
                .w(relative(body.viewed))
                .rounded(zpx(3.0))
                .bg(t.ink),
        )
        .into_any_element();
    let resend = body.resend.as_ref().map(|resend| {
        let badge = div()
            .id(SharedString::from(resend.id.clone()))
            .relative()
            .px(zpx(6.0))
            .py(zpx(2.0))
            .rounded(zpx(3.0))
            .bg(t.bad.opacity(0.15))
            .typed(Type::Ui)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(t.bad)
            .child(resend.label.clone());
        let badge = match resend.live() {
            true => {
                let act = resend.act.clone();
                badge
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, w, cx| this.act(&act, w, cx)))
            }
            false => badge.opacity(0.6),
        };
        div()
            .flex()
            .child(tracked(resend.id.clone(), badge))
            .into_any_element()
    });
    let comments = body.comments.map(|(addressed, sent)| {
        div()
            .flex()
            .gap(zpx(4.0))
            .typed(Type::Ui)
            .text_color(t.ink_2)
            .child("Your comments")
            .child(
                div()
                    .tabular()
                    .text_color(t.ink)
                    .child(format!("{addressed} / {sent}")),
            )
            .child("addressed")
            .into_any_element()
    });
    let notes = body.notes.as_ref().map(|notes| {
        div()
            .typed(Type::Ui)
            .text_color(t.ink_2)
            .child(notes.clone())
            .into_any_element()
    });
    let changed = (!body.changed.is_empty()).then(|| changed_list(&body.changed, cx));
    let untouched = body.untouched.as_ref().map(|untouched| {
        div()
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .child(untouched.clone())
            .into_any_element()
    });
    let review = body
        .review
        .as_ref()
        .map(|b| widgets::render(b, LifecycleSteps::act, cx));
    let footer = tracked("review-footer", div().relative())
        .flex()
        .items_center()
        .gap(zpx(8.0))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .gap(zpx(4.0))
                .overflow_hidden()
                .typed(Type::Meta)
                .tabular()
                .text_color(t.ink_dim)
                .child(div().flex_none().child(body.files.clone()))
                .child(diff(body.additions, body.deletions, cx)),
        )
        .when_some(review, |el, b| el.child(b))
        .into_any_element();
    [
        Some(progress),
        resend,
        comments,
        notes,
        changed,
        untouched,
        Some(footer),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// "Changed since your review", each file's name in the code font as Tauri's `font-mono`.
fn changed_list(
    changed: &[(ChangedFile, Btn<Act>)],
    cx: &mut Context<LifecycleSteps>,
) -> AnyElement {
    let t = tokens(cx);
    let rows: Vec<AnyElement> = (changed.iter())
        .map(|(file, row)| {
            let el = div()
                .id(SharedString::from(row.id.clone()))
                .relative()
                .h(zpx(28.0))
                .w_full()
                .px(zpx(6.0))
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .rounded(zpx(6.0))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .typed(Type::Meta)
                        .font_family(fonts::mono().family)
                        .text_color(t.ink)
                        .child(row.label.clone()),
                )
                .child(
                    diff(file.additions, file.deletions, cx)
                        .flex_none()
                        .typed(Type::Meta),
                );
            let el = match row.live() {
                true => {
                    let act = row.act.clone();
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.5)))
                        .on_click(cx.listener(move |this, _, w, cx| this.act(&act, w, cx)))
                }
                false => el.opacity(0.5),
            };
            tracked(row.id.clone(), el).into_any_element()
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .gap(zpx(4.0))
        .child(
            div()
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child("CHANGED SINCE YOUR REVIEW"),
        )
        .child(div().flex().flex_col().children(rows))
        .into_any_element()
}
