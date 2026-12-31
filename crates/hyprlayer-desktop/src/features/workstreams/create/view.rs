//! The dialog's render: the branch list, type of work, base or where, the notes and the footer.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, ElementId, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, StyledText, TextRun, Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::dialog::Cancel;
use gpui_component::tooltip::Tooltip;
use hyprlayer_ui::dialog::{Size, sized, title};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::input::Input;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;
use crate::format::basename;
use hyprlayer_ui::button::Click;
use hyprlayer_ui::select::Choice;

use super::{CreateWorkstream, Form, Pick, Place, TypePick, change_count, non_empty, on};

impl CreateWorkstream {
    /// `Discard`'s confirm, then the discard and the same create again.
    fn confirm_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let count = change_count(self.dirty().flatten());
        let folder = basename(&self.project).to_string();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let discard = {
                let this = this.clone();
                move |window: &mut Window, cx: &mut App| {
                    window.close_dialog(cx);
                    let _ = this.update(cx, |t, cx| t.discard(window, cx));
                }
            };
            sized(dialog, Size::Md, window)
                .centered()
                .close_button(false)
                .pt(zpx(12.0))
                .title(title("Discard changes?"))
                .child(
                    div()
                        .mt(zpx(20.0))
                        .typed(Type::Body)
                        .line_height(prose(Type::Body))
                        .text_color(t.ink_dim)
                        .child(rich(&[
                            (format!("Discard {count} in ").as_str(), None, t.ink_dim),
                            (folder.as_str(), Some(fonts::mono().family), t.ink),
                            ("? Modified files go back to the last commit; untracked files are left alone. This cannot be undone.", None, t.ink_dim),
                        ])),
                )
                .child(
                    div()
                        .mt(zpx(16.0))
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(hyprlayer_ui::button::ghost_button(
                            "discard-cancel",
                            "Cancel",
                            false,
                            hyprlayer_ui::button::click(|window, cx| window.close_dialog(cx)),
                            cx,
                        ))
                        .child(danger("discard-confirm", "Discard", false, hyprlayer_ui::button::click(discard), cx)),
                )
        });
    }
}

/// `leading-prose`: 1.65, floored to whole pixels as WebKit lays the line box out.
fn prose(token: Type) -> gpui::Rems {
    zpx((token.spec().size * 1.65).floor())
}

/// A run of text with spans in another face or color, wrapping as one paragraph.
fn rich(parts: &[(&str, Option<&'static str>, Hsla)]) -> StyledText {
    let text: String = parts.iter().map(|(s, ..)| *s).collect();
    let runs = parts
        .iter()
        .filter(|(s, ..)| !s.is_empty())
        .map(|(s, family, color)| TextRun {
            len: s.len(),
            font: gpui::font(family.unwrap_or(Type::Body.spec().family)),
            color: *color,
            background_color: None,
            underline: None,
            strikethrough: None,
        })
        .collect();
    StyledText::new(text).with_runs(runs)
}

/// `Button variant="danger"`: a red-ink outline that tints on hover.
fn danger(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.bad.opacity(0.25))
            .typed(Type::Body)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.bad_ink)
            .child(label.into())
            .map(|el| match disabled {
                true => el.opacity(0.5),
                false => el
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.bad.opacity(0.1)))
                    .on_click(move |_, window, cx| on(window, cx)),
            }),
    )
}

impl CreateWorkstream {
    fn render_branches(&self, form: &Form, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let pending = self.create.busy;
        let row = |id: SharedString,
                   key: Key,
                   label: String,
                   detail: Option<&'static str>,
                   selected: bool,
                   pick: Pick| {
            let this = this.clone();
            tracked(
                id.clone(),
                div()
                    .id(ElementId::Name(id))
                    .relative()
                    .w_full()
                    .px(zpx(12.0))
                    .py(zpx(6.0))
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .typed(Type::Body)
                    .when(selected, |el| {
                        el.bg(t.accent.opacity(0.15)).child(
                            div()
                                .absolute()
                                .inset_0()
                                .border_1()
                                .border_color(t.accent.opacity(0.3)),
                        )
                    })
                    .map(|el| match (pending, selected) {
                        (true, _) => el.opacity(0.5),
                        (false, true) => el,
                        (false, false) => el
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.edge.opacity(0.4))),
                    })
                    .when(!pending, |el| {
                        el.on_click(move |_, _, cx| {
                            let pick = pick.clone();
                            let _ = this.update(cx, |t, cx| t.pick_branch(pick, cx));
                        })
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.ink_dim)
                            .child(icon(key, IconSize::Sm)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_color(t.ink)
                            .child(label),
                    )
                    .children(detail.map(|d| {
                        div()
                            .flex_none()
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(d)
                    })),
            )
            .into_any_element()
        };
        let line = |id: &'static str, text: String, token: Type| {
            tracked(
                id,
                div()
                    .relative()
                    .px(zpx(12.0))
                    .py(zpx(8.0))
                    .typed(token)
                    .text_color(t.ink_dim)
                    .child(text),
            )
            .into_any_element()
        };
        let rows = form.rows();
        let loading = form.bases.loading();
        let empty = (!loading && rows.is_empty() && !form.query.trim().is_empty())
            .then(|| format!("No branches match “{}”.", form.query));
        // index.css gives every scrollbar an 8px gutter, which an overflowing list takes from its rows.
        let tall = 8.0
            + 30.0 * (1 + rows.len()) as f32
            + [
                (loading, 34.0),
                (empty.is_some(), 34.0),
                (self.fetching, 32.0),
            ]
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, h)| h)
            .sum::<f32>()
            > 192.0;
        let items: Vec<AnyElement> = [row(
            "create-new-branch".into(),
            Key::Add,
            "New branch".into(),
            Some("named from your title"),
            form.is_new(),
            Pick::New,
        )]
        .into_iter()
        .chain(loading.then(|| {
            line(
                "create-branch-loading",
                "Loading branches…".into(),
                Type::Body,
            )
        }))
        .chain(empty.map(|text| line("create-branch-empty", text, Type::Body)))
        .chain(rows.iter().map(|b| {
            row(
                format!("create-branch:{b}").into(),
                Key::Branch,
                b.clone(),
                form.detail(b),
                form.picked() == Some(b.as_str()),
                Pick::Branch(b.clone()),
            )
        }))
        .chain(self.fetching.then(|| {
            line(
                "create-fetching",
                "Fetching remote branches…".into(),
                Type::Ui,
            )
        }))
        .collect();
        // The search sits flush in the box: no radius, only a rule under it.
        let search = tracked(
            "create-branch",
            div()
                .relative()
                .w_full()
                .border_b_1()
                .border_color(t.edge.opacity(0.6))
                .child(
                    <Input as gpui::Styled>::h(
                        hyprlayer_ui::field::input(&self.query, window, cx)
                            .bordered(false)
                            .rounded(zpx(0.0)),
                        zpx(30.0),
                    )
                    .disabled(pending || loading),
                ),
        );
        hyprlayer_ui::card::labeled(
            "Branch",
            div()
                .w_full()
                .overflow_hidden()
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .child(search)
                .child(
                    div()
                        .id("create-branch-list")
                        .max_h(zpx(192.0))
                        .overflow_y_scroll()
                        .py(zpx(4.0))
                        .when(tall, |el| el.pr(zpx(8.0)))
                        .children(items),
                ),
            cx,
        )
    }

    fn render_type(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let choices: Vec<Choice> = [Choice::new("", "General")]
            .into_iter()
            .chain(
                form.types()
                    .into_iter()
                    .map(|p| Choice::new(p.prefix, p.label)),
            )
            .collect();
        let pick = hyprlayer_ui::segmented::pick(move |v, _, cx| {
            let chosen = TypePick::Chosen(non_empty(v));
            let _ = this.update(cx, |t, cx| {
                t.kind = chosen;
                cx.notify();
            });
        });
        let (head, tail) = form.preview();
        let control = div()
            .w_full()
            .child(
                hyprlayer_ui::select::select_always(
                    "create-prefix",
                    &form.type_prefix().unwrap_or_default(),
                    choices,
                    self.create.busy || form.prefixes.loading(),
                    &self.menus,
                    pick,
                    cx,
                )
                .w_full(),
            )
            .child(tracked(
                "create-preview",
                div()
                    .relative()
                    .mt(zpx(6.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(rich(&[
                        ("Preview: ", None, t.ink_dim),
                        (head.as_str(), Some(fonts::mono().family), t.ink),
                        (tail, Some(fonts::mono().family), t.ink.opacity(0.6)),
                    ])),
            ));
        hyprlayer_ui::card::labeled("Type of work", control, cx)
    }

    fn render_base(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let loading = form.bases.loading();
        let choices: Vec<Choice> = match loading {
            true => vec![Choice::new("", "Loading branches…")],
            false => form
                .base_options()
                .into_iter()
                .map(|b| Choice::new(b.clone(), b))
                .collect(),
        };
        let pick = hyprlayer_ui::segmented::pick(move |v, _, cx| {
            let base = v.to_string();
            let _ = this.update(cx, |t, cx| {
                t.base = Some(base);
                cx.notify();
            });
        });
        let value = if loading {
            String::new()
        } else {
            form.base_value()
        };
        hyprlayer_ui::card::labeled(
            "Branched from",
            hyprlayer_ui::select::select(
                "create-base",
                &value,
                choices,
                self.create.busy || loading,
                &self.menus,
                pick,
                cx,
            )
            .w_full(),
            cx,
        )
    }

    fn render_where(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let current = form.current_selected();
        let picked = form.picked().unwrap_or_default().to_string();
        let pick = hyprlayer_ui::segmented::pick(move |v, _, cx| {
            let place = if v == "here" {
                Place::Here
            } else {
                Place::Worktree
            };
            let _ = this.update(cx, |t, cx| {
                t.place = place;
                cx.notify();
            });
        });
        let control = hyprlayer_ui::segmented::segmented_with(
            "create-where",
            &[
                ("worktree", "New worktree", current),
                ("here", "My checkout", false),
            ],
            form.place.key(),
            pick,
            Ground::Panel,
            cx,
        );
        let control = div().flex().child(match current {
            true => div()
                .id("create-where-tip")
                .tooltip(move |window, cx| {
                    Tooltip::new(format!(
                        "{picked} is already checked out here. Use My checkout."
                    ))
                    .build(window, cx)
                })
                .child(control)
                .into_any_element(),
            false => control.into_any_element(),
        });
        hyprlayer_ui::card::labeled("Where", control, cx)
    }

    fn render_card(title: &str, detail: &str, cx: &App) -> Stateful<Div> {
        let t = tokens(cx);
        tracked(
            "create-worktree-card",
            div()
                .id("create-worktree-card")
                .relative()
                .w_full()
                .flex()
                .items_start()
                .gap(zpx(10.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .px(zpx(12.0))
                .py(zpx(10.0))
                .child(
                    div()
                        .flex_none()
                        .mt(zpx(2.0))
                        .text_color(t.ink_dim)
                        .child(icon(Key::Folder, IconSize::Sm)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink)
                                .child(title.to_string()),
                        )
                        // `dir="rtl"`: the ellipsis leads, so the folder's own name stays visible.
                        .child(
                            div()
                                .mt(zpx(2.0))
                                .typed(Type::Ui)
                                .font_family(fonts::mono().family)
                                .text_color(t.ink_dim)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis_start()
                                .child(detail.to_string()),
                        ),
                ),
        )
    }

    fn render_dirty(&self, form: &Form, count: Option<u32>, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let tone = tokens(cx).attention;
        let this = cx.weak_entity();
        let branch = non_empty(form.current()).unwrap_or_else(|| "this branch".into());
        let target = form.picked().unwrap_or_default().to_string();
        let left = self.left_behind(form, cx).map(|v| {
            let id = v.item.id.clone();
            let archived = v
                .item
                .archived_at
                .map(crate::format::relative_time)
                .unwrap_or_else(|| "just now".into());
            div()
                .flex()
                .items_center()
                .gap(zpx(12.0))
                .border_t_1()
                .border_color(t.edge)
                .px(zpx(12.0))
                .py(zpx(10.0))
                .child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Archive, IconSize::Md)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .truncate()
                                .text_color(t.ink)
                                .child(v.item.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child(format!("left it here · archived {archived}")),
                        ),
                )
                .child(hyprlayer_ui::button::ghost_button(
                    "create-unarchive",
                    "Unarchive",
                    self.recovering(),
                    on(&this, move |w, window, cx| {
                        w.unarchive(id.clone(), window, cx)
                    }),
                    cx,
                ))
        });
        tracked(
            "create-dirty",
            div()
                .relative()
                .w_full()
                .overflow_hidden()
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .typed(Type::Body)
                .child(
                    div()
                        .flex()
                        .gap(zpx(12.0))
                        .p(zpx(12.0))
                        .child(
                            div()
                                .flex_none()
                                .mt(zpx(2.0))
                                .size(zpx(28.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(zpx(6.0))
                                .border_1()
                                .border_color(tone.opacity(0.3))
                                .bg(tone.opacity(0.15))
                                .text_color(tone)
                                .child(icon(Key::Warning, IconSize::Sm)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.ink)
                                        .child("Your checkout has uncommitted work"),
                                )
                                .child(
                                    div()
                                        .mt(zpx(2.0))
                                        .truncate()
                                        .typed(Type::Meta)
                                        .text_color(t.ink_dim)
                                        .child(format!("{} on {branch}", change_count(count))),
                                )
                                .child(
                                    div().mt(zpx(8.0)).line_height(prose(Type::Body)).child(rich(&[
                                        ("Switching it to ", None, t.ink_dim),
                                        (target.as_str(), Some(fonts::mono().family), t.ink),
                                        (" would carry that work across, so nothing was created.", None, t.ink_dim),
                                    ])),
                                ),
                        ),
                )
                .children(left),
        )
    }

    fn render_footer(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let (id, label, enabled) = self.primary(form);
        let recovering = self.recovering();
        let commit = match form.owner() {
            Some(_) => on(&this, |w, window, cx| w.go_to_owner(window, cx)),
            None => on(&this, |w, window, cx| w.submit(window, cx)),
        };
        let discard = self.dirty().map(|count| {
            div().mr_auto().child(danger(
                "create-discard",
                format!("Discard {}", change_count(count)),
                self.create.busy || recovering,
                on(&this, |w, window, cx| w.confirm_discard(window, cx)),
                cx,
            ))
        });
        div()
            .flex()
            .justify_end()
            .gap(zpx(8.0))
            .children(discard)
            .child(hyprlayer_ui::button::ghost_button(
                "create-cancel",
                "Cancel",
                self.create.busy || recovering,
                on(&this, |w, window, cx| w.close(window, cx)),
                cx,
            ))
            .child(hyprlayer_ui::button::primary_button(
                id,
                label,
                !enabled,
                self.create.busy && form.owner().is_none(),
                commit,
                cx,
            ))
    }
}

impl Render for CreateWorkstream {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let form = self.form(cx);
        let this = cx.weak_entity();
        let git = !form.folder;
        let pending = self.create.busy;
        let note = |id: &'static str, e: &UiError, dismiss: Option<Click>, cx: &App| {
            crate::error::error_note(id, e, dismiss, cx).into_any_element()
        };
        let dismiss = |f: fn(&mut CreateWorkstream)| {
            on(&this, move |w, _, cx| {
                f(w);
                cx.notify();
            })
        };
        let place = match (git, self.card(&form), form.is_new()) {
            (false, ..) => None,
            (true, Some((title, detail)), _) => Some(match form.owner() {
                Some(_) => Self::render_card(&title, &detail, cx).into_any_element(),
                None => {
                    hyprlayer_ui::card::labeled("Where", Self::render_card(&title, &detail, cx), cx)
                        .into_any_element()
                }
            }),
            (true, None, true) => Some(self.render_base(&form, cx).into_any_element()),
            (true, None, false) => Some(self.render_where(&form, cx).into_any_element()),
        };
        let notes: Vec<AnyElement> = [
            form.bases
                .error()
                .filter(|_| git)
                .map(|e| note("create-bases-error", e, None, cx)),
            form.prefixes
                .error()
                .filter(|_| git && form.is_new())
                .map(|e| note("create-prefixes-error", e, None, cx)),
            match (self.dirty(), &self.create.error) {
                (Some(count), _) => Some(self.render_dirty(&form, count, cx).into_any_element()),
                (None, Some(e)) => Some(note(
                    "create-error",
                    e,
                    Some(dismiss(|w| w.create.error = None)),
                    cx,
                )),
                (None, None) => None,
            },
            self.discard.error.as_ref().map(|e| {
                note(
                    "create-discard-error",
                    e,
                    Some(dismiss(|w| w.discard.error = None)),
                    cx,
                )
            }),
            self.restore.error.as_ref().map(|e| {
                note(
                    "create-restore-error",
                    e,
                    Some(dismiss(|w| w.restore.error = None)),
                    cx,
                )
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        tracked(
            "create-workstream",
            div()
                .id("create-workstream")
                .relative()
                .track_focus(&self.focus)
                // `DropdownSelect`: Escape closes only the open list.
                .on_action(cx.listener(|this, _: &Cancel, _, cx| {
                    if this.menus.read(cx).open.is_some() {
                        this.menus.update(cx, |m, cx| {
                            m.open = None;
                            cx.notify();
                        });
                    } else {
                        cx.propagate();
                    }
                }))
                .w_full()
                .pt(zpx(20.0))
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(tracked(
                    "create-title",
                    div().relative().w_full().child(
                        hyprlayer_ui::field::input(&self.title, window, cx).disabled(pending),
                    ),
                ))
                .when(git, |el| el.child(self.render_branches(&form, window, cx)))
                .when(git && form.is_new(), |el| {
                    el.child(self.render_type(&form, cx))
                })
                .children(place)
                .child(tracked(
                    "create-hint",
                    div()
                        .relative()
                        .typed(Type::Ui)
                        .line_height(prose(Type::Ui))
                        .text_color(t.ink_dim)
                        .child(form.hint()),
                ))
                .children(notes)
                .child(self.render_footer(&form, cx)),
        )
    }
}
