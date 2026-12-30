//! What sits under a diff line or above the diff: `NoteConversation`, `CommentThread` and
//! `CommentComposer`. A `Slot` is the diff's block view for one line; it reads the tab to paint.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, EntityId, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div,
};
use gpui_component::button::Button;
use hyprlayer_core::runtime::reviews::{ReviewComment, ReviewNote, ReviewView};
use hyprlayer_models::review::{ReviewCommentState, ReviewNoteKind, ReviewSide};
use hyprlayer_ui::badge::{Tone, soft as badge, tag};
use hyprlayer_ui::button::{Look, Scale, Variant, button, small as small_button, web_button_state};
use hyprlayer_ui::cursor;
use hyprlayer_ui::dialog::{Ask, ask};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::input::{Escape, Textarea};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};

use super::ReviewTab;
use super::keyboard::Stop;
use super::model::{Compose, Item, Thread, review_side};
use hyprlayer_ui::diff::Side;

pub struct Slot {
    tab: WeakEntity<ReviewTab>,
    side: Side,
    line: u32,
}

impl Slot {
    pub fn new(tab: WeakEntity<ReviewTab>, side: Side, line: u32) -> Self {
        Self { tab, side, line }
    }
}

impl Render for Slot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(tab) = self.tab.upgrade() else {
            return div();
        };
        let this = tab.read(cx);
        let items = this
            .placed
            .slots
            .get(&(self.side, self.line))
            .cloned()
            .unwrap_or_default();
        div()
            .py(zpx(6.))
            .pr(zpx(16.))
            .max_w(zpx(680.))
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .children(items.iter().map(|i| item(this, &self.tab, i, window, cx)))
    }
}

/// A click that runs `f` on the tab.
pub fn act(
    tab: &WeakEntity<ReviewTab>,
    f: impl Fn(&mut ReviewTab, &mut Window, &mut Context<ReviewTab>) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let tab = tab.clone();
    move |_, window, cx| {
        let _ = tab.update(cx, |t, cx| f(t, window, cx));
    }
}

pub fn item(
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    item: &Item,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let Some(review) = tab.data(cx) else {
        return div().into_any_element();
    };
    match item {
        Item::Note {
            id,
            replies,
            outdated,
        } => review
            .notes
            .iter()
            .find(|n| n.id == *id)
            .map(|note| note_conversation(tab, weak, review, note, replies, *outdated, window, cx))
            .unwrap_or_else(|| div().into_any_element()),
        Item::Thread {
            root,
            outdated,
            context,
        } => tab
            .thread_by_root(review, root, cx)
            .map(|thread| thread_card(tab, weak, &thread, *outdated, *context, false, window, cx))
            .unwrap_or_else(|| div().into_any_element()),
        Item::Composer(c) => composer(tab, weak, c, window, cx),
    }
}

fn stopped(
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    stop: Stop,
    inset: f32,
    el: impl IntoElement,
    window: &Window,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let over = zpx(-inset.min(8.));
    let high = zpx(if inset > 0. { -5. } else { 0. });
    let mark = tab.mark(&stop, window, cx).map(|bright| {
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .absolute()
                    .left(over)
                    .right(over)
                    .top(high)
                    .bottom(high)
                    .rounded(zpx(4.))
                    .when(bright, |d| d.bg(t.cursor.wash)),
            )
            .child(
                cursor::bar(bright, &t)
                    .left(zpx(-inset))
                    .top(high)
                    .bottom(high)
                    .rounded(zpx(2.)),
            )
            .child(tab.chaser(weak))
    });
    let weak = weak.clone();
    div()
        .relative()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            let stop = stop.clone();
            let _ = weak.update(cx, |t, cx| t.point_at(stop, cx));
        })
        .child(el)
        .children(mark)
}

fn card(t: &Tokens) -> Div {
    div()
        .rounded(zpx(6.))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
}

fn state_badge(c: &ReviewComment, agent: &str) -> (String, Tone) {
    match c.state {
        ReviewCommentState::Pending => ("Pending".into(), Tone::Dim),
        ReviewCommentState::Saved => ("Saved".into(), Tone::Accent),
        ReviewCommentState::Sending => ("Sending".into(), Tone::Warn),
        ReviewCommentState::Sent if c.addressed => ("Addressed".into(), Tone::Accent),
        ReviewCommentState::Sent => (format!("Sent to {agent}"), Tone::Ok),
    }
}

/// `formatRelativeTime`.
fn ago(epoch_ms: f64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0., |d| d.as_millis() as f64);
    let seconds = ((now - epoch_ms) / 1000.).max(0.).floor() as u64;
    if seconds < 10 {
        return "just now".into();
    }
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    let token = if seconds < 60 {
        format!("{seconds}s")
    } else if minutes < 60 {
        format!("{minutes}m")
    } else if hours < 24 {
        format!("{hours}h")
    } else if days < 7 {
        format!("{days}d")
    } else if days / 7 < 5 {
        format!("{}w", days / 7)
    } else if days < 365 {
        format!("{}mo", days / 30)
    } else {
        format!("{}y", days / 365)
    };
    format!("{token} ago")
}

fn fold_label(resolved: bool, outdated: bool) -> String {
    [
        resolved.then_some("Resolved"),
        outdated.then_some("Outdated"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

/// A resolved or outdated conversation folded to one row, as GitHub does.
fn folded_bar(
    id: &str,
    resolved: bool,
    outdated: bool,
    summary: String,
    weak: &WeakEntity<ReviewTab>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let edge = t.edge;
    let target = id.to_string();
    tracked_with(
        || format!("review-show:{id}"),
        card(&t)
            .id(SharedString::from(format!("review-show:{id}")))
            .relative()
            .px(zpx(12.))
            .py(zpx(6.))
            .flex()
            .items_center()
            .gap(zpx(6.))
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(edge.opacity(0.5)))
            .child(icon(
                if resolved { Key::Check } else { Key::Warning },
                IconSize::Xs,
            ))
            .child(format!("{} · {summary} ·", fold_label(resolved, outdated)))
            .child(div().text_color(t.ink_2).child("Show"))
            .on_click(act(weak, move |tab, _, cx| tab.toggle_shown(&target, cx))),
    )
    .into_any_element()
}

fn collapse(id: &str, weak: &WeakEntity<ReviewTab>, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let target = id.to_string();
    let edge = t.edge;
    tracked_with(
        || format!("review-hide:{id}"),
        div()
            .id(SharedString::from(format!("review-hide:{id}")))
            .relative()
            .size(zpx(24.))
            .rounded(zpx(4.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(edge.opacity(0.6)))
            .child(icon(Key::ChevronDown, IconSize::Xs))
            .on_click(act(weak, move |tab, _, cx| tab.toggle_shown(&target, cx))),
    )
    .into_any_element()
}

fn line_context(side: ReviewSide, line: u32, text: &str, t: &Tokens) -> Div {
    let removed = side == ReviewSide::Original;
    div()
        .typed(Type::Meta)
        .text_color(t.ink_dim)
        .truncate()
        .child(
            div()
                .flex()
                .gap(zpx(6.))
                .child(
                    div()
                        .flex_none()
                        .text_color(if removed { t.bad } else { t.ink_4 })
                        .child(format!("{}{line}", if removed { "−" } else { "" })),
                )
                .child(text.to_string()),
        )
}

fn small(id: String, label: &'static str, cx: &App) -> hyprlayer_ui::button::ButtonFrame {
    button(
        SharedString::from(id),
        label,
        Variant::Subtle,
        Ground::Panel,
        cx,
    )
    .h(zpx(24.))
    .px(zpx(10.))
}

/// `CommentThread`; `embedded` drops the card, for a thread answering a note inside its box.
// `window` is only for hinting the button icon; the rest is what the card draws.
#[expect(clippy::too_many_arguments)]
fn thread_card(
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    thread: &Thread,
    outdated: bool,
    context: bool,
    embedded: bool,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let root = thread.root;
    let count = crate::format::plural(thread.size(), "comment");
    let folds = root.resolved || outdated;
    if tab.folds(&root.id, outdated, cx) {
        let bar = folded_bar(&root.id, root.resolved, outdated, count, weak, cx);
        let stop = Stop::Comment(root.id.clone());
        return stopped(tab, weak, stop, 0., bar, window, cx).into_any_element();
    }
    let agent = tab.agent_label(cx);
    let header = folds.then(|| {
        div()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .child(icon(
                if root.resolved {
                    Key::Check
                } else {
                    Key::Warning
                },
                IconSize::Xs,
            ))
            .child(
                div()
                    .flex_1()
                    .child(format!("{} · {count}", fold_label(root.resolved, outdated))),
            )
            .child(collapse(&root.id, weak, cx))
    });
    let bodies = std::iter::once(root)
        .chain(thread.replies.iter().copied())
        .map(|c| {
            let stop = Stop::Comment(c.id.clone());
            let body = comment_body(tab, weak, c, agent, window, cx);
            stopped(tab, weak, stop, 12., body, window, cx)
        });
    let reply = Compose::Reply(root.id.clone());
    let footer = if tab.composers.contains_key(&reply) {
        composer(tab, weak, &reply, window, cx)
    } else {
        let (r1, r2) = (root.id.clone(), root.id.clone());
        let resolved = root.resolved;
        let busy = tab.busy.contains(&root.id);
        div()
            .flex()
            .items_center()
            .gap(zpx(8.))
            .child(tracked_with(
                || format!("review-reply:{}", root.id),
                small(format!("review-reply:{}", root.id), "Reply", cx)
                    .on_click(act(weak, move |tab, window, cx| {
                        tab.compose_reply(&r1, window, cx)
                    })),
            ))
            .child(tracked_with(
                || format!("review-resolve:{}", root.id),
                small_button(
                    Button::new(SharedString::from(format!("review-resolve:{}", root.id))),
                    if resolved { "Resolved" } else { "Resolve" },
                )
                .relative()
                .outline()
                .icon(icon(Key::Check, IconSize::Xs).for_control(IconSize::Sm, window))
                .loading(busy)
                .on_click(act(weak, move |tab, _, cx| tab.resolve(&r2, !resolved, cx))),
            ))
            .into_any_element()
    };
    let body = div()
        .flex()
        .flex_col()
        .gap(zpx(8.))
        .when(!embedded, |d| d.px(zpx(12.)).py(zpx(10.)))
        .when(embedded, |d| d.px(zpx(12.)).pb(zpx(10.)))
        .children(header)
        .when(context, |d| {
            d.child(line_context(
                root.side,
                root.current_line.unwrap_or(root.line),
                &root.anchor_text,
                &t,
            ))
        })
        .child(div().flex().flex_col().gap(zpx(10.)).children(bodies))
        .child(footer);
    let el = if embedded { body } else { card(&t).child(body) };
    tracked_with(|| format!("review-thread:{}", root.id), el.relative()).into_any_element()
}

fn comment_body(
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    c: &ReviewComment,
    agent: &str,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let (label, tone) = state_badge(c, agent);
    let edit = Compose::Edit(c.id.clone());
    let editing = tab.composers.contains_key(&edit);
    let editable = matches!(
        c.state,
        ReviewCommentState::Pending | ReviewCommentState::Saved
    );
    let actions = (editable && !editing).then(|| {
        let (e, d) = (c.id.clone(), c.id.clone());
        let deleting = tab.busy.contains(&c.id);
        div()
            .flex()
            .gap(zpx(4.))
            .child(tracked_with(
                || format!("review-edit:{}", c.id),
                small(format!("review-edit:{}", c.id), "Edit", cx)
                    .on_click(act(weak, move |tab, window, cx| {
                        tab.compose_edit(&e, window, cx)
                    })),
            ))
            .child(tracked_with(
                || format!("review-delete:{}", c.id),
                small(format!("review-delete:{}", c.id), "Delete", cx)
                    .when(deleting, |b| b.opacity(0.5))
                    .on_click({
                        let weak = weak.clone();
                        move |_, window, cx| confirm_delete(&weak, &d, window, cx)
                    }),
            ))
    });
    div()
        .flex()
        .flex_col()
        .gap(zpx(6.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(zpx(8.))
                .child(badge(label, tone, Ground::Panel, &t))
                .child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_4)
                        .child(ago(c.created_at)),
                )
                .child(div().flex_1())
                .children(actions),
        )
        .child(if editing {
            composer(tab, weak, &edit, window, cx)
        } else {
            div()
                .typed(Type::Body)
                .line_height(Type::Body.leading(PROSE))
                .text_color(t.ink)
                .child(c.body.clone())
                .into_any_element()
        })
        .into_any_element()
}

/// Delete asks first; only a pending or saved comment offers it.
pub fn confirm_delete(tab: &WeakEntity<ReviewTab>, id: &str, window: &mut Window, cx: &mut App) {
    let (tab, id) = (tab.clone(), id.to_string());
    let words = Ask {
        title: "Delete this comment?",
        detail: "This can't be undone.",
        cancel: ("review-delete-cancel", "Cancel"),
        confirm: ("review-delete-confirm", "Delete"),
    };
    let delete = move |_: &mut Window, cx: &mut App| {
        let _ = tab.update(cx, |t, cx| t.delete(&id, cx));
    };
    ask(words, delete, window, cx);
}

pub fn confirm_discard(
    tab: WeakEntity<ReviewTab>,
    draft: EntityId,
    window: &mut Window,
    cx: &mut App,
) {
    let words = Ask {
        title: "Discard this draft?",
        detail: "This can't be undone.",
        cancel: ("review-discard-cancel", "Keep it"),
        confirm: ("review-discard-confirm", "Discard"),
    };
    let discard = move |_: &mut Window, cx: &mut App| {
        let _ = tab.update(cx, |t, cx| {
            if let Some(compose) = t.compose_of(draft) {
                t.close_composer(&compose, cx);
            }
        });
    };
    ask(words, discard, window, cx);
}

fn kind_tag(kind: ReviewNoteKind, t: &Tokens) -> Div {
    match kind {
        ReviewNoteKind::Note => tag("Note", Tone::Dim, Ground::Panel, t),
        ReviewNoteKind::OutsidePlanScope => {
            tag("Outside plan scope", Tone::Accent, Ground::Panel, t)
        }
    }
}

/// A note and its replies in one box, folded once the note is resolved or outdated. A reply
/// resolves its note, so the box stays open while the reviewer writes in it.
// `window` is only for hinting the button icon; the rest is what the card draws.
#[expect(clippy::too_many_arguments)]
fn note_conversation(
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    review: &ReviewView,
    note: &ReviewNote,
    replies: &[String],
    outdated: bool,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let answers: Vec<Thread> = replies
        .iter()
        .filter_map(|id| tab.thread_by_root(review, id, cx))
        .collect();
    let reply_count: usize = answers.iter().map(Thread::size).sum();
    let compose = Compose::Note(note.id.clone());
    let composing = tab.composers.contains_key(&compose);
    let folds = note.resolved || outdated;
    let kind = match note.kind {
        ReviewNoteKind::Note => "Note",
        ReviewNoteKind::OutsidePlanScope => "Outside plan scope",
    };
    let stop = Stop::Note(note.id.clone());
    if tab.note_folds(&note.id, outdated, cx) {
        let summary = if reply_count > 0 {
            format!("{kind} · {}", crate::format::plural(reply_count, "comment"))
        } else {
            kind.to_string()
        };
        let bar = folded_bar(&note.id, note.resolved, outdated, summary, weak, cx);
        return stopped(tab, weak, stop, 0., bar, window, cx).into_any_element();
    }
    let (n1, n2) = (note.id.clone(), note.id.clone());
    let resolved = note.resolved;
    let can_reply = answers.is_empty() && !composing;
    let header = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(zpx(8.))
        .child(
            div()
                .text_color(t.ink_dim)
                .child(icon(Key::Doc, IconSize::Xs)),
        )
        .child(kind_tag(note.kind, &t))
        .when(outdated, |d| {
            d.child(tag("Outdated", Tone::Warn, Ground::Panel, &t))
        })
        .child(
            div()
                .typed(Type::Meta)
                .text_color(t.ink_4)
                .child(ago(note.created_at)),
        )
        .child(div().flex_1())
        .when(can_reply, |d| {
            d.child(tracked_with(
                || format!("review-note-reply:{}", note.id),
                small(format!("review-note-reply:{}", note.id), "Reply", cx)
                    .on_click(act(weak, move |tab, window, cx| {
                        tab.compose_note_reply(&n1, window, cx)
                    })),
            ))
        })
        .child(tracked_with(
            || format!("review-note-resolve:{}", note.id),
            small_button(
                Button::new(SharedString::from(format!(
                    "review-note-resolve:{}",
                    note.id
                ))),
                if resolved { "Resolved" } else { "Resolve" },
            )
            .relative()
            .outline()
            .icon(icon(Key::Check, IconSize::Xs).for_control(IconSize::Sm, window))
            .loading(tab.busy.contains(&note.id))
            .on_click(act(weak, move |tab, _, cx| {
                tab.resolve_note(&n2, !resolved, cx)
            })),
        ))
        .when(folds, |d| d.child(collapse(&note.id, weak, cx)));
    let card_body = div()
        .px(zpx(12.))
        .py(zpx(10.))
        .flex()
        .flex_col()
        .gap(zpx(6.))
        .when(note.resolved, |d| d.opacity(0.6))
        .child(header)
        .child(
            div()
                .typed(Type::Body)
                .line_height(Type::Body.leading(PROSE))
                .text_color(t.ink)
                .child(note.body.clone()),
        )
        .children(note.task.as_ref().map(|task| {
            div()
                .typed(Type::UiSm)
                .text_color(t.ink_dim)
                .truncate()
                .child(format!("Plan task · {task}"))
        }));
    let embedded = answers.iter().map(|th| {
        thread_card(
            tab,
            weak,
            th,
            th.root.current_line.is_none(),
            false,
            true,
            window,
            cx,
        )
    });
    tracked_with(
        || format!("review-note:{}", note.id),
        card(&t)
            .relative()
            .flex()
            .flex_col()
            .child(stopped(tab, weak, stop, 0., card_body, window, cx))
            .children(embedded)
            .when(composing, |d| {
                d.child(
                    div()
                        .px(zpx(12.))
                        .pb(zpx(10.))
                        .child(composer(tab, weak, &compose, window, cx)),
                )
            }),
    )
    .into_any_element()
}

fn composer(
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    compose: &Compose,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let Some(c) = tab.composers.get(compose) else {
        return div().into_any_element();
    };
    let t = tokens(cx);
    let key = compose.key();
    let empty = c.input.read(cx).value().trim().is_empty();
    let editing = matches!(compose, Compose::Edit(_));
    let (draft, esc) = (c.input.entity_id(), compose.clone());
    let cancel_id = format!("review-compose-cancel:{key}");
    let send_id = format!("review-compose-send:{key}");
    let esc_tab = weak.clone();
    let gone = tab.gone(compose, cx);
    let line = match compose {
        Compose::Line { side, line, .. } if c.outdated || gone.is_some() || tab.no_diff(cx) => {
            Some(line_context(review_side(*side), *line, &c.anchor, &t))
        }
        _ => None,
    };
    let el = tracked_with(
        || format!("review-compose:{key}"),
        div()
            .id(("review-compose", draft))
            .relative()
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .when(!editing, |d| {
                d.p(zpx(10.))
                    .rounded(zpx(6.))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
            })
            .on_action(move |_: &Escape, window, cx| {
                let _ = esc_tab.update(cx, |tab, cx| tab.leave_composer(&esc, window, cx));
            })
            .children(gone.map(|what| {
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .truncate()
                    .child(format!("{what} is no longer in the review"))
            }))
            .children(line)
            .child(
                div()
                    .rounded(zpx(4.))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.surface)
                    .px(zpx(10.))
                    .py(zpx(6.))
                    .child(
                        Textarea::new(&c.input)
                            .appearance(false)
                            .bordered(false)
                            .typed(Type::Body),
                    ),
            )
            .children(c.error.as_ref().map(|e| {
                div()
                    .typed(Type::Body)
                    .text_color(t.bad_ink)
                    .child(e.message.clone())
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim)
                            .when(!editing, |d| d.child("Held until you submit the review")),
                    )
                    .child(tracked(
                        cancel_id.clone(),
                        small(cancel_id, "Cancel", cx)
                            .when(c.sending, |b| b.opacity(0.5))
                            .when(!c.sending, |b| {
                                b.on_click(act(weak, move |tab, window, cx| {
                                    if let Some(compose) = tab.compose_of(draft) {
                                        tab.discard(&compose, window, cx)
                                    }
                                }))
                            }),
                    ))
                    .child(tracked(
                        send_id.clone(),
                        web_button_state(
                            SharedString::from(send_id),
                            if editing { "Save" } else { "Add to review" },
                            Look::Primary,
                            Scale::Sm,
                            c.sending || c.queued,
                            empty,
                            cx,
                        )
                        .when(!(empty || c.sending || c.queued), |b| {
                            b.on_click(act(weak, move |tab, _, cx| {
                                if let Some(compose) = tab.compose_of(draft) {
                                    tab.send_composer(&compose, cx)
                                }
                            }))
                        }),
                    )),
            ),
    );
    if editing {
        return el.into_any_element();
    }
    let stop = Stop::Draft(compose.clone());
    stopped(tab, weak, stop, 0., el, window, cx).into_any_element()
}
