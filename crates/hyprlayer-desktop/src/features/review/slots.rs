//! What sits under a diff line or above the diff: `NoteConversation`, `CommentThread` and
//! `CommentComposer`. A `Slot` is the diff's block view for one line; it reads the tab to paint.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, ClickEvent, Context, Div, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window,
};
use gpui_component::button::Button;
use gpui_component::{Sizable as _, WindowExt as _};
use hyprlayer_core::runtime::reviews::{ReviewComment, ReviewNote, ReviewView};
use hyprlayer_models::review::{ReviewCommentState, ReviewNoteKind, ReviewSide};
use hyprlayer_ui::button::{button, primary as primary_button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::input::{Escape, Textarea};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _, PROSE};

use super::model::{self, Compose, Item, Thread};
use super::ReviewTab;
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
        } => model::group_threads(&review.comments)
            .iter()
            .find(|t| t.root.id == *root)
            .map(|thread| thread_card(tab, weak, thread, *outdated, *context, false, window, cx))
            .unwrap_or_else(|| div().into_any_element()),
        Item::Composer(c) => composer(tab, weak, c, cx),
    }
}

fn card(t: &Tokens) -> Div {
    div()
        .rounded(zpx(6.))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
}

#[derive(Clone, Copy)]
pub enum Tone {
    Dim,
    Accent,
    Warn,
    Ok,
    Bad,
}

pub fn badge(label: impl Into<SharedString>, tone: Tone, t: &Tokens) -> Div {
    pill(label, tone, t)
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
}

pub fn tag(label: impl Into<SharedString>, tone: Tone, t: &Tokens) -> Div {
    pill(label, tone, t)
        .typed(Type::Meta)
        .font_weight(FontWeight::SEMIBOLD)
}

fn pill(label: impl Into<SharedString>, tone: Tone, t: &Tokens) -> Div {
    let (bg, ink): (Hsla, Hsla) = match tone {
        Tone::Dim => (t.panel_2, t.ink_dim),
        Tone::Accent => (t.accent_soft, t.accent),
        Tone::Warn => (t.warn.opacity(0.12), t.warn_ink),
        Tone::Ok => (t.ok.opacity(0.12), t.ok),
        Tone::Bad => (t.bad.opacity(0.12), t.bad_ink),
    };
    div()
        .flex_none()
        .px(zpx(6.))
        .py(zpx(1.))
        .rounded(zpx(3.))
        .bg(bg)
        .text_color(ink)
        .child(label.into())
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
    tracked(
        format!("review-show:{id}"),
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
    tracked(
        format!("review-hide:{id}"),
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

fn small(id: String, label: &'static str, cx: &App) -> gpui::Stateful<Div> {
    button(SharedString::from(id), label, Variant::Subtle, cx)
        .h(zpx(24.))
        .px(zpx(10.))
}

/// `CommentThread`; `embedded` drops the card, for a thread answering a note inside its box.
// `window` is only for hinting the button icon; the rest is what the card draws.
#[allow(clippy::too_many_arguments)]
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
    let count = model::plural(thread.size(), "comment");
    let folds = root.resolved || outdated;
    if folds && !tab.shown.contains(&root.id) {
        return folded_bar(&root.id, root.resolved, outdated, count, weak, cx);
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
        .map(|c| comment_body(tab, weak, c, agent, cx));
    let reply = Compose::Reply(root.id.clone());
    let footer = if tab.composers.contains_key(&reply) {
        composer(tab, weak, &reply, cx)
    } else {
        let (r1, r2) = (root.id.clone(), root.id.clone());
        let resolved = root.resolved;
        let busy = tab.busy.contains(&root.id);
        div()
            .flex()
            .items_center()
            .gap(zpx(8.))
            .child(tracked(
                format!("review-reply:{}", root.id),
                small(format!("review-reply:{}", root.id), "Reply", cx)
                    .on_click(act(weak, move |tab, window, cx| {
                        tab.compose_reply(&r1, window, cx)
                    })),
            ))
            .child(tracked(
                format!("review-resolve:{}", root.id),
                Button::new(SharedString::from(format!("review-resolve:{}", root.id)))
                    .relative()
                    .small()
                    .outline()
                    .icon(icon(Key::Check, IconSize::Xs).for_control(IconSize::Sm, window))
                    .label(if resolved { "Resolved" } else { "Resolve" })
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
    tracked(format!("review-thread:{}", root.id), el.relative()).into_any_element()
}

fn comment_body(
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    c: &ReviewComment,
    agent: &str,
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
            .child(tracked(
                format!("review-edit:{}", c.id),
                small(format!("review-edit:{}", c.id), "Edit", cx)
                    .on_click(act(weak, move |tab, window, cx| {
                        tab.compose_edit(&e, window, cx)
                    })),
            ))
            .child(tracked(
                format!("review-delete:{}", c.id),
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
                .child(badge(label, tone, &t))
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
            composer(tab, weak, &edit, cx)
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
fn confirm_delete(tab: &WeakEntity<ReviewTab>, id: &str, window: &mut Window, cx: &mut App) {
    let (tab, id) = (tab.clone(), id.to_string());
    window.open_dialog(cx, move |dialog, window, cx| {
        let confirm = {
            let (tab, id) = (tab.clone(), id.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let _ = tab.update(cx, |t, cx| t.delete(&id, cx));
            }
        };
        sized(dialog, Size::Sm, window)
            .title(hyprlayer_ui::dialog::title("Delete this comment?"))
            .child(
                div()
                    .typed(Type::Body)
                    .text_color(tokens(cx).ink_dim)
                    .child("This can't be undone."),
            )
            .footer(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .gap(zpx(8.))
                    .child(
                        button("review-delete-cancel", "Cancel", Variant::Subtle, cx)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(tracked(
                        "review-delete-confirm",
                        button("review-delete-confirm", "Delete", Variant::Danger, cx)
                            .on_click(confirm),
                    )),
            )
    });
}

fn kind_tag(kind: ReviewNoteKind, t: &Tokens) -> Div {
    match kind {
        ReviewNoteKind::Note => tag("Note", Tone::Dim, t),
        ReviewNoteKind::OutsidePlanScope => tag("Outside plan scope", Tone::Accent, t),
    }
}

/// A note and its replies in one box, folded once the note is resolved or outdated. A reply
/// resolves its note, so the box stays open while the reviewer writes in it.
// `window` is only for hinting the button icon; the rest is what the card draws.
#[allow(clippy::too_many_arguments)]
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
    let threads = model::group_threads(&review.comments);
    let answers: Vec<&Thread> = threads
        .iter()
        .filter(|th| replies.contains(&th.root.id))
        .collect();
    let reply_count: usize = answers.iter().map(|th| th.size()).sum();
    let compose = Compose::Note(note.id.clone());
    let composing = tab.composers.contains_key(&compose);
    let folds = note.resolved || outdated;
    let kind = match note.kind {
        ReviewNoteKind::Note => "Note",
        ReviewNoteKind::OutsidePlanScope => "Outside plan scope",
    };
    if folds && !composing && !tab.shown.contains(&note.id) {
        let summary = if reply_count > 0 {
            format!("{kind} · {}", model::plural(reply_count, "comment"))
        } else {
            kind.to_string()
        };
        return folded_bar(&note.id, note.resolved, outdated, summary, weak, cx);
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
        .when(outdated, |d| d.child(tag("Outdated", Tone::Warn, &t)))
        .child(
            div()
                .typed(Type::Meta)
                .text_color(t.ink_4)
                .child(ago(note.created_at)),
        )
        .child(div().flex_1())
        .when(can_reply, |d| {
            d.child(tracked(
                format!("review-note-reply:{}", note.id),
                small(format!("review-note-reply:{}", note.id), "Reply", cx)
                    .on_click(act(weak, move |tab, window, cx| {
                        tab.compose_note_reply(&n1, window, cx)
                    })),
            ))
        })
        .child(tracked(
            format!("review-note-resolve:{}", note.id),
            Button::new(SharedString::from(format!(
                "review-note-resolve:{}",
                note.id
            )))
            .relative()
            .small()
            .outline()
            .icon(icon(Key::Check, IconSize::Xs).for_control(IconSize::Sm, window))
            .label(if resolved { "Resolved" } else { "Resolve" })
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
    tracked(
        format!("review-note:{}", note.id),
        card(&t)
            .relative()
            .flex()
            .flex_col()
            .child(card_body)
            .children(embedded)
            .when(composing, |d| {
                d.child(
                    div()
                        .px(zpx(12.))
                        .pb(zpx(10.))
                        .child(composer(tab, weak, &compose, cx)),
                )
            }),
    )
    .into_any_element()
}

/// `CommentComposer`: Cmd/Ctrl+Enter sends, Escape cancels unless a send is in flight, and the
/// text clears only once sent.
fn composer(
    tab: &ReviewTab,
    weak: &WeakEntity<ReviewTab>,
    compose: &Compose,
    cx: &App,
) -> AnyElement {
    let Some(c) = tab.composers.get(compose) else {
        return div().into_any_element();
    };
    let t = tokens(cx);
    let key = compose.key();
    let empty = c.input.read(cx).value().trim().is_empty();
    let editing = matches!(compose, Compose::Edit(_));
    let (cancel, send, esc) = (compose.clone(), compose.clone(), compose.clone());
    let cancel_id = format!("review-compose-cancel:{key}");
    let send_id = format!("review-compose-send:{key}");
    let esc_tab = weak.clone();
    tracked(
        format!("review-compose:{key}"),
        div()
            .id(SharedString::from(format!("review-compose:{key}")))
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
            .on_action(move |_: &Escape, _, cx| {
                let esc = esc.clone();
                let _ = esc_tab.update(cx, |tab, cx| tab.close_composer(&esc, cx));
            })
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
                                b.on_click(act(weak, move |tab, _, cx| {
                                    tab.close_composer(&cancel, cx)
                                }))
                            }),
                    ))
                    .child(tracked(
                        send_id.clone(),
                        primary_button(
                            Button::new(SharedString::from(send_id))
                                .relative()
                                .small()
                                .label(if editing { "Save" } else { "Add to review" })
                                .loading(c.sending)
                                .on_click(act(weak, move |tab, _, cx| {
                                    tab.send_composer(&send, cx)
                                })),
                            empty || c.sending,
                            cx,
                        ),
                    )),
            ),
    )
    .into_any_element()
}
