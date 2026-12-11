//! `promptHistory.ts` and `PromptHistoryStack.tsx`: alt+up and alt+down walk the session's own
//! prompts over a stashed draft, and a stack of bars at the session's top right recalls one.

use std::ops::Range;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, AnyElement, App, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_ui::popover::{self, Place};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::composer::Composer;

const MAX_HISTORY: usize = 15;
const MAX_VISIBLE: usize = 8;

/// The session's user messages, a repeat in a row once, the newest `MAX_HISTORY`.
pub fn user_prompts(items: &[TranscriptItem]) -> Vec<String> {
    let mut texts: Vec<&str> = items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.dedup();
    let skip = texts.len().saturating_sub(MAX_HISTORY);
    texts.into_iter().skip(skip).map(str::to_string).collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Nav {
    /// The prompt shown; `None` while not walking.
    pub index: Option<usize>,
    /// The draft the walk started from.
    stash: String,
}

pub struct Recall {
    pub nav: Nav,
    pub draft: String,
}

fn shown(prompts: &[String], index: usize, stash: String) -> Option<Recall> {
    let draft = prompts.get(index)?.clone();
    let nav = Nav {
        index: Some(index),
        stash,
    };
    Some(Recall { nav, draft })
}

/// The first step stashes the draft and shows the newest; it stops at the oldest.
pub fn prev(prompts: &[String], nav: &Nav, draft: &str) -> Option<Recall> {
    match nav.index {
        None => shown(prompts, prompts.len().checked_sub(1)?, draft.to_string()),
        Some(0) => None,
        Some(i) => shown(prompts, i - 1, nav.stash.clone()),
    }
}

/// Past the newest it gives the stash back and stops walking.
pub fn next(prompts: &[String], nav: &Nav) -> Option<Recall> {
    let index = nav.index?;
    if index + 1 >= prompts.len() {
        let draft = nav.stash.clone();
        return Some(Recall {
            nav: Nav::default(),
            draft,
        });
    }
    shown(prompts, index + 1, nav.stash.clone())
}

pub fn at(prompts: &[String], nav: &Nav, draft: &str, index: usize) -> Option<Recall> {
    let stash = match nav.index {
        None => draft.to_string(),
        Some(_) => nav.stash.clone(),
    };
    shown(prompts, index, stash)
}

/// The bars shown: the newest `max`, slid back to keep the active one in view.
fn window(count: usize, active: Option<usize>, max: usize) -> Range<usize> {
    if count <= max {
        return 0..count;
    }
    let start = active.map_or(count - max, |a| a.min(count - max));
    start..start + max
}

/// What the stack shows, from its composer.
pub struct Shown {
    pub prompts: Vec<String>,
    pub active: Option<usize>,
    pub hovered: Option<usize>,
}

/// `PromptHistoryStack`, placed by its parent at the session's top right; `None` while the
/// session has no prompts, has ended, or asks a question.
pub fn stack(composer: &Entity<Composer>, cx: &App) -> Option<AnyElement> {
    let Shown {
        prompts,
        active,
        hovered,
    } = composer.read(cx).history(cx)?;
    let t = tokens(cx);
    let range = window(prompts.len(), active, MAX_VISIBLE);
    let newest = prompts.len() - 1;
    let more = (range.start > 0).then(|| {
        tracked(
            "history:more",
            div()
                .relative()
                .typed(Type::Tag)
                .line_height(relative(1.))
                .text_color(t.ink_dim.opacity(0.4))
                .child("···"),
        )
    });
    let bars = range.map(|i| {
        let tone = match i {
            _ if Some(i) == active => t.accent,
            _ if i == newest => t.ink_dim.opacity(0.6),
            _ => t.ink_dim.opacity(0.3),
        };
        let preview = (hovered == Some(i)).then(|| {
            tracked(
                "history:preview",
                div()
                    .w(zpx(288.))
                    .max_h(zpx(160.))
                    .overflow_hidden()
                    .rounded(zpx(8.))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .p(zpx(8.))
                    .shadow_xl()
                    .typed(Type::Ui)
                    .text_color(t.ink)
                    .child(prompts[i].clone()),
            )
        });
        let (click, hover) = (composer.clone(), composer.clone());
        div()
            .relative()
            .children(
                preview.map(|p| popover::float(popover::Layer::Page, Place::Before, zpx(8.), p)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("history:{i}")))
                    .flex()
                    .items_center()
                    .py(zpx(4.))
                    .cursor_pointer()
                    .on_hover(move |over, _, cx| {
                        hover.update(cx, |c, cx| c.hover_prompt(i, *over, cx));
                    })
                    .on_click(move |_, window, cx| {
                        click.update(cx, |c, cx| c.recall_at(i, window, cx));
                    })
                    .child(tracked_with(
                        || format!("history:bar:{i}"),
                        div()
                            .relative()
                            .h(zpx(2.))
                            .w(zpx(20.))
                            .rounded_full()
                            .bg(tone),
                    )),
            )
    });
    let stack = div()
        .id("history")
        .absolute()
        .right(zpx(16.))
        .top(zpx(12.))
        .flex()
        .flex_col()
        .items_end()
        .gap(zpx(3.))
        .opacity(0.6)
        .hover(|s| s.opacity(1.))
        .when_some(more, |el, more| el.child(more))
        .children(bars);
    Some(stack.into_any_element())
}
