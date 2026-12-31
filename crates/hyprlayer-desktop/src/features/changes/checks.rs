//! `PrChecksPanel`: an open PR's CI checks, its merge conflict and review block, under every aside view.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div, relative,
};
use hyprlayer_core::pr::{
    CheckBucket, ChecksState, MergeState, PrChecks, PrState, PrStatus, ReviewDecision,
};
use hyprlayer_ui::dot::pulsing as dot;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};
use serde_json::{Value, json};

use super::{ChangesPanel, spinner, tip};
use crate::effects;

const ROW: &str = "checks-row";

pub struct Checks {
    panel: WeakEntity<ChangesPanel>,
    collapsed: bool,
    pub docked: bool,
}

/// What the panel shows for one open PR.
struct Shown<'a> {
    pr: &'a PrStatus,
    conflict: bool,
    review: Option<ReviewDecision>,
    state: ChecksState,
    count: String,
    content: bool,
}

fn shown(pr: &PrStatus) -> Option<Shown<'_>> {
    (pr.state == PrState::Open).then_some(())?;
    let conflict = pr.merge_state == MergeState::Dirty;
    let review = pr.review_decision.filter(|d| {
        matches!(
            d,
            ReviewDecision::ReviewRequired | ReviewDecision::ChangesRequested
        )
    });
    let checks = !pr.checks.list.is_empty();
    let base = match conflict {
        true => ChecksState::Failing,
        false => pr.checks.state,
    };
    let waiting = review.is_some() && matches!(base, ChecksState::Passing | ChecksState::None);
    let count = match (conflict, waiting, checks) {
        (true, _, _) => "conflict".to_string(),
        (_, true, _) => "review".to_string(),
        (_, _, true) => count(&pr.checks),
        _ => "none yet".to_string(),
    };
    Some(Shown {
        pr,
        conflict,
        review,
        state: if waiting { ChecksState::Pending } else { base },
        count,
        content: checks || conflict || review.is_some(),
    })
}

/// `checksCount`.
fn count(c: &PrChecks) -> String {
    let parts: Vec<String> = [
        (c.failed > 0).then(|| format!("{} failing", c.failed)),
        (c.pending > 0).then(|| format!("{} running", c.pending)),
    ]
    .into_iter()
    .flatten()
    .collect();
    match parts.is_empty() {
        true => format!("{}/{}", c.passed, c.total),
        false => parts.join(" · "),
    }
}

fn state_name(s: ChecksState) -> &'static str {
    match s {
        ChecksState::Passing => "passing",
        ChecksState::Failing => "failing",
        ChecksState::Pending => "pending",
        ChecksState::None => "none",
    }
}

fn bucket_name(b: CheckBucket) -> &'static str {
    match b {
        CheckBucket::Pass => "pass",
        CheckBucket::Fail => "fail",
        CheckBucket::Pending => "pending",
        CheckBucket::Skipping => "skipping",
        CheckBucket::Cancel => "cancel",
    }
}

impl Checks {
    pub fn new(panel: WeakEntity<ChangesPanel>) -> Self {
        Checks {
            panel,
            collapsed: false,
            docked: false,
        }
    }

    fn pr(&self, cx: &App) -> Option<PrStatus> {
        self.panel.upgrade()?.read(cx).known(cx)
    }

    pub fn dump(&self, pr: Option<&PrStatus>) -> Value {
        let Some(s) = pr.and_then(shown) else {
            return Value::Null;
        };
        json!({
            "state": state_name(s.state),
            "count": s.count,
            "open": s.content && !self.collapsed,
            "conflict": s.conflict,
            "review": s.review.map(|d| review_text(d).0),
            "rows": s.pr.checks.list.iter().map(|c| json!({
                "name": c.name, "bucket": bucket_name(c.bucket), "url": c.url,
            })).collect::<Vec<_>>(),
        })
    }
}

impl Render for Checks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pr = self.pr(cx);
        let Some(s) = pr.as_ref().and_then(shown) else {
            return div();
        };
        let t = tokens(cx);
        let open = s.content && !self.collapsed;
        let chevron = s.content.then(|| {
            icon(
                if open {
                    Key::ChevronDown
                } else {
                    Key::ChevronRight
                },
                IconSize::Xs,
            )
        });
        let header = div()
            .id("changes-checks")
            .relative()
            .flex()
            .flex_none()
            .h(zpx(36.0))
            .items_center()
            .gap(zpx(8.0))
            .px(zpx(12.0))
            .when(s.content, |el| {
                el.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                    this.collapsed = !this.collapsed;
                    cx.notify();
                }))
            })
            .child(
                div()
                    .flex()
                    .w(zpx(12.0))
                    .flex_none()
                    .justify_center()
                    .text_color(t.ink_dim)
                    .children(chevron),
            )
            .child(status_dot(s.state, &t))
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child("CI CHECKS"),
            )
            .child(
                div()
                    .ml_auto()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(s.count.clone()),
            );
        let list = open.then(|| {
            div()
                .id("changes-checks-list")
                .min_h_0()
                .flex_1()
                .overflow_y_scroll()
                .border_t_1()
                .border_color(t.edge)
                .py(zpx(4.0))
                .children(s.conflict.then(|| conflict_row(&s.pr.url, &t)))
                .children(s.review.map(|d| review_row(d, &s.pr.url, &t)))
                .children(
                    (s.pr.checks.list.iter().enumerate())
                        .map(|(i, c)| check_row(i, &c.name, c.bucket, c.url.clone(), &t)),
                )
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .max_h(relative(0.45))
            .border_t_1()
            .when(self.docked, |el| el.border_l_1().bg(t.panel))
            .border_color(t.edge)
            .child(tracked("changes-checks", header))
            .children(list)
    }
}

/// `StatusDot`.
fn status_dot(state: ChecksState, t: &Tokens) -> AnyElement {
    let (fill, pulse) = match state {
        ChecksState::Passing => (t.ok, false),
        ChecksState::Failing => (t.bad, false),
        ChecksState::Pending => (t.warn, true),
        ChecksState::None => (t.ink_dim.opacity(0.4), false),
    };
    dot("changes-checks-dot", 8.0, fill, pulse)
}

/// `CheckGlyph`.
fn glyph(bucket: CheckBucket, t: &Tokens) -> AnyElement {
    let tinted = |key, tone| {
        div()
            .text_color(tone)
            .child(icon(key, IconSize::Xs))
            .into_any_element()
    };
    match bucket {
        CheckBucket::Pending => spinner(IconSize::Xs, t).into_any_element(),
        CheckBucket::Fail => tinted(Key::Close, t.bad_ink),
        CheckBucket::Skipping => tinted(Key::CheckSkipped, t.ink_dim),
        CheckBucket::Cancel => tinted(Key::CheckCancelled, t.ink_dim),
        CheckBucket::Pass => tinted(Key::Check, t.ok),
    }
}

/// The external glyph a row shows on hover.
fn external(group: SharedString) -> Div {
    div()
        .flex_none()
        .opacity(0.0)
        .group_hover(group, |s| s.opacity(0.6))
        .child(icon(Key::External, IconSize::Xs))
}

/// The glyph column: `w-3 shrink-0 text-center font-mono`.
fn mark(child: impl IntoElement) -> Div {
    div()
        .flex()
        .w(zpx(12.0))
        .flex_none()
        .justify_center()
        .font_family(fonts::mono().family)
        .child(child)
}

fn link(url: String) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    move |_, _, cx| effects::open_link(url.clone(), cx)
}

fn check_row(
    i: usize,
    name: &str,
    bucket: CheckBucket,
    url: Option<String>,
    t: &Tokens,
) -> AnyElement {
    let id = SharedString::from(format!("changes-checks:{i}"));
    let group = SharedString::from(format!("{ROW}-{i}"));
    let row = div()
        .id(id.clone())
        .group(group.clone())
        .relative()
        .flex()
        .w_full()
        .items_center()
        .gap(zpx(8.0))
        .px(zpx(12.0))
        .py(zpx(6.0))
        .typed(Type::Ui)
        .tooltip(tip(url.clone().unwrap_or_else(|| name.to_string())))
        .child(mark(glyph(bucket, t)))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_color(t.ink)
                .child(name.to_string()),
        );
    let row: Stateful<Div> = match url {
        Some(url) => {
            let edge = t.edge;
            row.cursor_pointer()
                .hover(move |s| s.bg(edge.opacity(0.5)))
                .on_click(link(url))
                .child(external(group))
        }
        None => row,
    };
    tracked(id, row).into_any_element()
}

/// `MergeConflictRow` and `ReviewBlockRow`: a bang, a title that opens the PR, a line of prose.
fn block_row(
    id: &'static str,
    tone: gpui::Hsla,
    (title, hint): (&'static str, &'static str),
    prose: &'static str,
    url: &str,
    t: &Tokens,
) -> AnyElement {
    let group = SharedString::from(format!("{id}-row"));
    let button = div()
        .id(id)
        .group(group.clone())
        .relative()
        .flex()
        .w_full()
        .items_center()
        .gap(zpx(8.0))
        .cursor_pointer()
        .typed(Type::Ui)
        .tooltip(tip(hint))
        .on_click(link(url.to_string()))
        .child(mark("!").text_color(tone))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tone)
                .child(title),
        )
        .child(external(group));
    div()
        .border_b_1()
        .border_color(t.edge)
        .px(zpx(12.0))
        .py(zpx(8.0))
        .child(tracked(id, button))
        .child(
            div()
                .mt(zpx(4.0))
                .pl(zpx(20.0))
                .typed(Type::UiSm)
                .line_height(Type::UiSm.leading(PROSE))
                .text_color(t.ink_dim)
                .child(prose),
        )
        .into_any_element()
}

fn conflict_row(url: &str, t: &Tokens) -> AnyElement {
    block_row(
        "changes-checks-conflict",
        t.bad,
        (
            "Merge conflict",
            "Open the PR on GitHub to resolve the conflict",
        ),
        "This branch conflicts with its base branch and must be resolved before it can be merged. Open the PR on GitHub to resolve the conflicts.",
        url,
        t,
    )
}

fn review_text(d: ReviewDecision) -> (&'static str, &'static str) {
    match d {
        ReviewDecision::ChangesRequested => (
            "Changes requested",
            "A reviewer requested changes. Address the feedback and get an approval before this can be merged.",
        ),
        _ => (
            "Review required",
            "At least one approving review is required before this can be merged. The Merge button unlocks once the PR is approved.",
        ),
    }
}

fn review_row(d: ReviewDecision, url: &str, t: &Tokens) -> AnyElement {
    let (title, prose) = review_text(d);
    block_row(
        "changes-checks-review",
        t.warn_ink,
        (title, "Open the PR on GitHub"),
        prose,
        url,
        t,
    )
}
