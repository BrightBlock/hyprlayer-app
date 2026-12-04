//! The review tab's layout: `ReviewHeader`, `FileTree` and `DiffPane`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, deferred, div, relative, Anchor, AnyElement, App, Context, Div, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::Sizable as _;
use hyprlayer_core::review::diff::ReviewFile;
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_models::FileChangeKind;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::button::{button, sm, Variant};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::input::Input;
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::model::{self, basename, dirname, Chip, Group, GroupBy, GroupKind};
use super::slots::{act, badge, item, tag, Tone};
use super::{coverage, ReviewTab, Showing};
use crate::effects::{self, Effect};
use crate::features::changes::{self, ship};
use crate::features::plan;
use crate::features::settings::ui::{segmented, Pick};
use crate::navigation::Navigation;
use crate::state::DiffMode;

/// `CHANGE_GLYPH`.
fn glyph(change: FileChangeKind, t: &Tokens) -> (&'static str, gpui::Hsla) {
    match change {
        FileChangeKind::Added => ("+", t.ok),
        FileChangeKind::Modified => ("M", t.accent),
        FileChangeKind::Deleted => ("−", t.bad),
        FileChangeKind::Renamed => ("R", t.warn_ink),
        FileChangeKind::Copied => ("C", t.warn_ink),
        FileChangeKind::Typechange => ("T", t.warn_ink),
        FileChangeKind::Other => ("?", t.ink_dim),
    }
}

fn glyph_cell(ch: &'static str, color: Hsla) -> Div {
    div()
        .w(zpx(12.))
        .flex_none()
        .text_center()
        .typed(Type::Meta)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(ch)
}

fn counts(file: &ReviewFile, t: &Tokens) -> Div {
    div()
        .flex_none()
        .flex()
        .gap(zpx(4.))
        .typed(Type::Meta)
        .tabular()
        .child(div().text_color(t.ok).child(format!("+{}", file.additions)))
        .child(
            div()
                .text_color(t.bad)
                .child(format!("−{}", file.deletions)),
        )
}

fn centered(text: &'static str, token: Type, color: Hsla) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .typed(token)
        .text_color(color)
        .child(text)
        .into_any_element()
}

/// `EmptyState`'s title.
fn empty(title: &'static str, t: &Tokens) -> AnyElement {
    centered(title, Type::Title, t.ink)
}

fn loading(t: &Tokens) -> AnyElement {
    centered("Loading…", Type::Ui, t.ink_dim)
}

impl Render for ReviewTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.goto.is_some() && self.data(cx).is_some() {
            cx.defer_in(window, |tab, window, cx| tab.arrive(window, cx));
        }
        self.hold_implement(cx);
        let weak = cx.weak_entity();
        let cx: &App = cx;
        let t = tokens(cx);
        let query = self.review.read(cx);
        let plan = self.plan_read(cx);
        let plan_tab = plan.as_ref().filter(|_| self.showing == Showing::Plan);
        let body = match query.last() {
            None => match query.error() {
                Some(e) => error_text(&e.message, &t),
                None => loading(&t),
            },
            Some(_) if plan_tab.is_some() => match plan_tab.and_then(|p| self.coverage(p, cx)) {
                Some(cards) => coverage::render(&cards, &weak, cx),
                None => match plan_tab.and_then(|p| p.error.as_ref()) {
                    Some(e) => error_text(&e.message, &t),
                    None => loading(&t),
                },
            },
            Some(review) if review.files.files.is_empty() => empty("No changes yet", &t),
            Some(review) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(self.tree(review, &weak, cx))
                .child(self.pane_view(review, &weak, cx))
                .into_any_element(),
        };
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(t.surface)
            .child(self.header(&weak, cx))
            .children(query.last().map(|r| {
                let plan = plan.as_ref().map(ReviewTab::plan_label);
                strip(r.files.files.len(), plan, self.showing, &weak, &t)
            }))
            .child(body)
    }
}

impl ReviewTab {
    fn header(&self, weak: &WeakEntity<ReviewTab>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let review = self.data(cx);
        let delivering = super::deliver::delivering(&self.ws, cx);
        let label = self.agent_label(cx);
        let chip = review.and_then(|r| model::chip(r, self.shipped(cx), self.agent_working(cx)));
        let chip = chip.map(|chip| match chip {
            Chip::Undelivered => tracked(
                "review-resend",
                div()
                    .id("review-resend")
                    .relative()
                    .cursor_pointer()
                    .when(delivering, |d| d.opacity(0.6))
                    .child(badge("Not delivered · Resend", Tone::Bad, &t))
                    .when(!delivering, |d| {
                        d.on_click(act(weak, |tab, _, cx| tab.resend(cx)))
                    }),
            )
            .into_any_element(),
            Chip::Shipped(n) => {
                badge(format!("Shipped · PR #{n}"), Tone::Ok, &t).into_any_element()
            }
            Chip::ChangesRequested { fixing } => badge(
                if fixing {
                    format!("Changes requested · {label} is fixing")
                } else {
                    "Changes requested".into()
                },
                Tone::Warn,
                &t,
            )
            .into_any_element(),
            Chip::Approved => badge("Approved", Tone::Ok, &t).into_any_element(),
        });
        let viewed = self.viewed(cx);
        let total = review.map_or(0, |r| r.files.files.len());
        let seen = self
            .ordered(cx)
            .iter()
            .filter(|f| viewed.contains(f.path.as_str()))
            .count();
        let unsent = review.map_or(0, model::unsent);
        let blocked = review.is_none_or(model::undelivered);
        let progress = (total > 0).then(|| {
            let pct = seen as f32 / total as f32;
            div()
                .flex()
                .items_center()
                .gap(zpx(8.))
                .when(seen < total, |d| {
                    let busy = self.marking_all;
                    d.child(tracked(
                        "review-mark-all",
                        sm(button(
                            "review-mark-all",
                            "Mark all viewed",
                            Variant::Ghost,
                            cx,
                        ))
                        .when(busy, |b| b.opacity(0.5).cursor_default())
                        .when(!busy, |b| {
                            b.on_click(act(weak, |tab, _, cx| tab.mark_all_viewed(cx)))
                        }),
                    ))
                })
                .child(
                    div()
                        .typed(Type::Meta)
                        .tabular()
                        .text_color(t.ink_dim)
                        .child(format!("{seen} / {total} viewed")),
                )
                .child(
                    div()
                        .w(zpx(112.))
                        .h(zpx(4.))
                        .rounded(zpx(3.))
                        .bg(t.panel_2)
                        .child(div().h_full().w(relative(pct)).rounded(zpx(3.)).bg(t.ink)),
                )
        });
        let submit = tracked(
            "review-submit",
            sm(button("review-submit", "Submit review", Variant::Ghost, cx))
                .when(unsent > 0, |b| {
                    b.child(badge(unsent.to_string(), Tone::Dim, &t))
                })
                .when(blocked, |b| b.opacity(0.5).cursor_default())
                .when(!blocked, |b| {
                    b.on_click(act(weak, |tab, window, cx| tab.open_submit(window, cx)))
                }),
        );
        let ws = self.workstream(cx);
        let plan_doc = self.plan_doc.as_ref().map(|(path, _, _)| {
            let from = ws.as_ref().map(|w| w.item.project_path.clone());
            plan_link(path.clone(), from, self.services.nav.clone(), &t)
        });
        let branch = ws
            .as_ref()
            .map(|w| w.item.branch.clone())
            .unwrap_or_default();
        let base = review
            .map(|r| r.files.base.clone())
            .or_else(|| ws.as_ref().map(|w| w.item.base_branch.clone()))
            .unwrap_or_default();
        let sep = || div().text_color(t.ink_4).child("·");
        let sub = div()
            .mt(zpx(4.))
            .flex()
            .items_center()
            .gap(zpx(8.))
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .when_some(plan_doc, |d, link| d.child(link).child(sep()))
            .child(div().truncate().child(format!("{branch} → {base}")))
            .when(review.is_some_and(|r| !r.files.base_resolved), |d| {
                d.child(sep()).child(tracked(
                    "review-base-missing",
                    div()
                        .relative()
                        .text_color(t.warn_ink)
                        .child("base not found · diffing against HEAD"),
                ))
            })
            .when_some(review, |d, r| {
                d.child(sep()).child(
                    div()
                        .flex()
                        .gap(zpx(8.))
                        .tabular()
                        .child(model::plural(total, "file"))
                        .child(
                            div()
                                .text_color(t.ok)
                                .child(format!("+{}", r.files.additions)),
                        )
                        .child(
                            div()
                                .text_color(t.bad)
                                .child(format!("−{}", r.files.deletions)),
                        ),
                )
            });
        div()
            .flex_none()
            .border_b_1()
            .border_color(t.edge)
            .bg(t.panel)
            .px(zpx(16.))
            .py(zpx(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(12.))
                    .child(back(self.services.nav.clone(), &t))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Title)
                            .text_color(t.ink)
                            .child("Review changes"),
                    )
                    .children(chip.map(|c| div().min_w_0().child(c)))
                    .child(div().flex_1())
                    .children(progress.map(|p| p.flex_none()))
                    .child(
                        div()
                            .flex_none()
                            .relative()
                            .child(submit)
                            // `Popover align="end"`: under Submit, right edges flush, 4px down.
                            .children(self.submit.as_ref().map(|s| {
                                div().absolute().right_0().top_full().child(
                                    deferred(
                                        anchored().anchor(Anchor::TopRight).snap_to_window().child(
                                            div().mt(zpx(4.)).child(s.render(self, weak, cx)),
                                        ),
                                    )
                                    .with_priority(1),
                                )
                            })),
                    )
                    .children(
                        changes::ship_for(&self.ws, cx)
                            .filter(|(_, gate)| !gate.live_pr)
                            .and_then(|_| {
                                ship::ship_button("review-ship", &self.ws, Variant::Primary, cx)
                            })
                            .map(|b| div().flex_none().child(b)),
                    ),
            )
            .child(sub)
            .into_any_element()
    }

    fn workstream(&self, cx: &App) -> Option<WorkstreamView> {
        self.services
            .nav
            .upgrade()
            .and_then(|n| n.read(cx).workstream(&self.ws, cx))
    }

    /// `Open`: the file in the default editor; a deleted file has nothing to open.
    fn open_button(&self, file: &ReviewFile, cx: &App) -> Option<AnyElement> {
        let editor = (file.change != FileChangeKind::Deleted)
            .then(|| self.open_in.read(cx).default_editor())
            .flatten()?;
        let effect = Effect::OpenPath {
            path: Path::new(&self.workstream(cx)?.item.worktree_path).join(&file.path),
            app: editor.open_with.clone(),
        };
        Some(
            tracked(
                "review-open-file",
                sm(button("review-open-file", "Open", Variant::Ghost, cx))
                    .on_click(move |_, _, cx| effects::run(effect.clone(), cx)),
            )
            .into_any_element(),
        )
    }

    fn tree(&self, review: &ReviewView, weak: &WeakEntity<ReviewTab>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let viewed = self.viewed(cx);
        let threads = model::group_threads(&review.comments);
        let open = model::open_counts(&threads, &review.notes);
        let selected = self.current(cx).map(|(_, f)| f.path.clone());
        let needle = self.filter.read(cx).value().trim().to_lowercase();
        let matches =
            |f: &&ReviewFile| needle.is_empty() || f.path.to_lowercase().contains(&needle);
        let changed: HashSet<&str> = review
            .changed_since_round
            .iter()
            .map(String::as_str)
            .collect();
        let changed: Vec<&ReviewFile> = review
            .files
            .files
            .iter()
            .filter(|f| changed.contains(f.path.as_str()))
            .filter(matches)
            .collect();
        let ctx = &RowCtx {
            viewed: &viewed,
            open: &open,
            selected: selected.as_deref(),
            weak,
        };
        let changed_rows = (!changed.is_empty()).then(|| {
            let title = div()
                .px(zpx(8.))
                .pt(zpx(10.))
                .pb(zpx(6.))
                .typed(Type::Ui)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink_2)
                .child("Changed since your review")
                .into_any_element();
            std::iter::once(title).chain(
                changed
                    .iter()
                    .map(|f| file_row(f, "review-changed", ctx, cx)),
            )
        });
        let (groups, toggle) = self.layout(cx);
        let group_rows = groups
            .into_iter()
            .filter_map(|group| {
                let files: Vec<&ReviewFile> = group.files.iter().copied().filter(matches).collect();
                // A filter drops the groups it empties; unfiltered, an empty task says so.
                if !needle.is_empty() && files.is_empty() {
                    return None;
                }
                let empty = (group.kind == GroupKind::Task && files.is_empty()).then(|| {
                    tracked(
                        format!("review-group-empty:{}", group.key),
                        div()
                            .pl(zpx(32.))
                            .pr(zpx(12.))
                            .pb(zpx(4.))
                            .typed(Type::Ui)
                            .text_color(t.ink_4)
                            .child("No code changes for this task."),
                    )
                    .into_any_element()
                });
                Some(
                    group_header(group, &t).into_iter().chain(empty).chain(
                        files
                            .into_iter()
                            .map(move |f| file_row(f, "review-file", ctx, cx)),
                    ),
                )
            })
            .flatten();
        let sections: Vec<AnyElement> = changed_rows
            .into_iter()
            .flatten()
            .chain(group_rows)
            .collect();
        let toggle = toggle.map(|by| {
            let value = match by {
                GroupBy::Task => "task",
                GroupBy::Folder => "folder",
            };
            let weak = weak.clone();
            let pick: Pick = Rc::new(move |v, _, cx| {
                let by = match v {
                    "task" => GroupBy::Task,
                    _ => GroupBy::Folder,
                };
                let _ = weak.update(cx, |tab, cx| tab.choose_group_by(by, cx));
            });
            div()
                .mt(zpx(8.))
                .flex()
                .items_center()
                .gap(zpx(8.))
                .child(
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Group by"),
                )
                .child(segmented(
                    "review-group-by",
                    &[("task", "Plan task"), ("folder", "Folder")],
                    value,
                    pick,
                    cx,
                ))
        });
        let none_match = sections.is_empty();
        div()
            .w(zpx(288.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(t.edge)
            .bg(t.panel)
            .child(
                div()
                    .flex_none()
                    .px(zpx(12.))
                    .pt(zpx(10.))
                    .pb(zpx(8.))
                    .border_b_1()
                    .border_color(t.edge_2)
                    .child(tracked(
                        "review-filter",
                        // `TextInput`; a single-line `Input` takes only its preset heights.
                        div()
                            .relative()
                            .h(zpx(28.))
                            .px(zpx(2.))
                            .flex()
                            .items_center()
                            .rounded(zpx(3.))
                            .border_1()
                            .border_color(t.edge)
                            .bg(t.panel_2)
                            .child(
                                Input::new(&self.filter)
                                    .small()
                                    .appearance(false)
                                    .typed(Type::Body),
                            ),
                    ))
                    .children(toggle),
            )
            .child(
                div()
                    .id("review-tree")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(zpx(4.))
                    .pb(zpx(10.))
                    .children(sections)
                    .when(none_match, |d| {
                        d.child(
                            div()
                                .px(zpx(8.))
                                .py(zpx(4.))
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child("No matching files"),
                        )
                    }),
            )
            .into_any_element()
    }

    fn pane_view(&self, review: &ReviewView, weak: &WeakEntity<ReviewTab>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let (Some(pane), Some((index, file))) = (&self.pane, self.current(cx)) else {
            return div().into_any_element();
        };
        let ordered = self.ordered(cx);
        let viewed = self.viewed(cx);
        let total = ordered.len();
        let is_viewed = viewed.contains(file.path.as_str());
        let all_viewed = total > 0 && ordered.iter().all(|f| viewed.contains(f.path.as_str()));
        let next = model::next_unviewed(&ordered, index, &viewed)
            .or_else(|| (total > 1).then(|| ordered[(index + 1) % total]));
        let sides = pane.sides.as_ref().and_then(|s| s.as_ref().ok());
        let one_sided = sides.is_some_and(|s| !s.original_exists || !s.modified_exists);
        let mode = if one_sided {
            DiffMode::Unified
        } else {
            self.mode
        };
        let open_notes = review
            .notes
            .iter()
            .filter(|n| n.path == file.path && !n.resolved)
            .collect::<Vec<_>>();
        let out_of_scope = open_notes
            .iter()
            .any(|n| n.kind == hyprlayer_models::review::ReviewNoteKind::OutsidePlanScope);
        let (ch, color) = glyph(file.change, &t);
        let dir = dirname(&file.path);
        let name = match &file.old_path {
            Some(old) => div()
                .text_color(t.ink)
                .child(format!("{old} → {}", file.path)),
            None => div()
                .flex()
                .when(!dir.is_empty(), |d| {
                    d.child(div().text_color(t.ink_4).child(format!("{dir}/")))
                })
                .child(
                    div()
                        .text_color(t.ink)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(basename(&file.path).to_string()),
                ),
        };
        let path = file.path.clone();
        let mode_button = |m: DiffMode, label: &'static str| {
            let id = match m {
                DiffMode::Unified => "review-mode:unified",
                DiffMode::Split => "review-mode:split",
            };
            let on = mode == m;
            let (panel, ink, dim) = (t.panel_2, t.ink, t.ink_dim);
            tracked(
                id,
                div()
                    .id(id)
                    .relative()
                    .h(zpx(22.))
                    .px(zpx(8.))
                    .flex()
                    .items_center()
                    .rounded(zpx(3.))
                    .typed(Type::Ui)
                    .text_color(if on { ink } else { dim })
                    .when(on, |d| d.bg(panel).font_weight(FontWeight::SEMIBOLD))
                    .when(one_sided, |d| d.opacity(0.5))
                    .when(!one_sided, |d| {
                        d.cursor_pointer()
                            .on_click(act(weak, move |tab, _, cx| tab.choose_mode(m, cx)))
                    })
                    .child(label),
            )
        };
        let step = |id: &'static str, forward: bool, key: Key| {
            let edge = t.edge;
            tracked(
                id,
                div()
                    .id(id)
                    .relative()
                    .size(zpx(24.))
                    .rounded(zpx(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(total < 2, |d| d.opacity(0.4))
                    .when(total >= 2, |d| {
                        d.cursor_pointer()
                            .hover(move |s| s.bg(edge.opacity(0.6)))
                            .on_click(act(weak, move |tab, _, cx| tab.step(forward, cx)))
                    })
                    .child(icon(key, IconSize::Sm)),
            )
        };
        let header = div()
            .h(zpx(40.))
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(8.))
            .px(zpx(16.))
            .border_b_1()
            .border_color(t.edge)
            .child(glyph_cell(ch, color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Meta)
                    .child(name),
            )
            .when(!file.binary, |d| d.child(counts(file, &t)))
            .when(!open_notes.is_empty(), |d| {
                d.child(tag(model::plural(open_notes.len(), "note"), Tone::Dim, &t))
            })
            .when(out_of_scope, |d| {
                d.child(tag("Outside plan scope", Tone::Accent, &t))
            })
            .child(
                div()
                    .flex_none()
                    .typed(Type::Meta)
                    .tabular()
                    .text_color(t.ink_4)
                    .child(format!("{} of {total}", index + 1)),
            )
            .child(step("review-prev-file", false, Key::ChevronLeft))
            .child(step("review-next-file", true, Key::ChevronRight))
            .children(self.open_button(file, cx))
            .child(tracked(
                "review-file-viewed",
                div()
                    .id("review-file-viewed")
                    .relative()
                    .h(zpx(24.))
                    .px(zpx(8.))
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .rounded(zpx(3.))
                    .border_1()
                    .border_color(t.edge)
                    .cursor_pointer()
                    .typed(Type::Ui)
                    .text_color(t.ink_2)
                    .child(check(is_viewed, &t))
                    .child("Viewed")
                    .on_click(act(weak, move |tab, _, cx| {
                        tab.set_viewed(&path, !is_viewed, cx)
                    })),
            ))
            .child(
                div()
                    .flex()
                    .gap(zpx(2.))
                    .p(zpx(2.))
                    .rounded(zpx(4.))
                    .border_1()
                    .border_color(t.edge)
                    .child(mode_button(DiffMode::Unified, "Unified"))
                    .child(mode_button(DiffMode::Split, "Side by side")),
            );
        let above = (!self.placed.above.is_empty()).then(|| {
            div()
                .id("review-above")
                .flex_none()
                .max_h(relative(0.4))
                .overflow_y_scroll()
                .border_b_1()
                .border_color(t.edge)
                .bg(t.panel_2.opacity(0.4))
                .px(zpx(16.))
                .pt(zpx(10.))
                .pb(zpx(12.))
                .flex()
                .flex_col()
                .gap(zpx(8.))
                .children(
                    self.placed
                        .above
                        .iter()
                        .map(|i| div().max_w(zpx(520.)).child(item(self, weak, i, cx))),
                )
        });
        let content = match (&pane.sides, &pane.diff) {
            _ if file.binary => empty("Binary file", &t),
            (Some(Err(e)), _) => div()
                .p(zpx(16.))
                .typed(Type::Body)
                .text_color(t.bad_ink)
                .child(e.message.clone())
                .into_any_element(),
            (Some(Ok(s)), _) if s.binary => empty("Binary file", &t),
            (Some(Ok(s)), _) if s.too_large => empty("File too large to diff", &t),
            (None, _) | (Some(Ok(_)), None) => loading(&t),
            (Some(Ok(_)), Some(diff)) => div()
                .flex_1()
                .min_h_0()
                .child(diff.clone())
                .into_any_element(),
        };
        let footer = div()
            .h(zpx(48.))
            .flex_none()
            .flex()
            .items_center()
            .justify_end()
            .gap(zpx(8.))
            .px(zpx(16.))
            .border_t_1()
            .border_color(t.edge)
            .when(all_viewed, |d| {
                d.child(
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(format!("All {} viewed.", model::plural(total, "file"))),
                )
            })
            .when_some(next.filter(|_| !all_viewed), |d, next| {
                d.child(tracked(
                    "review-next",
                    Button::new("review-next")
                        .relative()
                        .primary()
                        .label(format!("Mark viewed, next: {}", basename(&next.path)))
                        .on_click(act(weak, |tab, _, cx| tab.viewed_next(cx))),
                ))
            });
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .children(above)
            .child(div().flex_1().min_h_0().flex().flex_col().child(content))
            .child(footer)
            .into_any_element()
    }
}

fn check(on: bool, t: &Tokens) -> Div {
    div()
        .size(zpx(14.))
        .rounded(zpx(3.))
        .border_1()
        .border_color(if on { t.accent } else { t.ink_4 })
        .when(on, |d| d.bg(t.accent))
        .flex()
        .items_center()
        .justify_center()
        .text_color(t.accent_ink)
        .when(on, |d| d.child(icon(Key::Check, IconSize::Xs)))
}

struct RowCtx<'a> {
    viewed: &'a HashSet<&'a str>,
    open: &'a HashMap<String, usize>,
    selected: Option<&'a str>,
    weak: &'a WeakEntity<ReviewTab>,
}

/// `GroupHeader`: a folder's `dir/`, or a task's title over its phase line and count.
fn group_header(group: Group, t: &Tokens) -> Option<AnyElement> {
    match group.kind {
        GroupKind::Folder => group.title.map(|title| {
            div()
                .px(zpx(8.))
                .pt(zpx(10.))
                .pb(zpx(4.))
                .typed(Type::Meta)
                .text_color(t.ink_4)
                .truncate()
                .child(title)
                .into_any_element()
        }),
        GroupKind::Task => Some(
            tracked(
                format!("review-group:{}", group.key),
                div()
                    .px(zpx(8.))
                    .pt(zpx(10.))
                    .pb(zpx(6.))
                    .child(
                        div()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink_2)
                            .truncate()
                            .children(group.title),
                    )
                    .children(group.detail.map(|detail| {
                        div()
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .truncate()
                            .child(detail)
                    })),
            )
            .into_any_element(),
        ),
    }
}

fn file_row(file: &ReviewFile, prefix: &str, ctx: &RowCtx, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let viewed = ctx.viewed.contains(file.path.as_str());
    let selected = ctx.selected == Some(file.path.as_str());
    let count = ctx.open.get(&file.path).copied().unwrap_or(0);
    let (ch, color) = glyph(file.change, &t);
    let name = match &file.old_path {
        Some(old) => format!("{} → {}", basename(old), basename(&file.path)),
        None => basename(&file.path).to_string(),
    };
    let id = format!("{prefix}:{}", file.path);
    let (pick, toggle) = (file.path.clone(), file.path.clone());
    let edge = t.edge;
    let ring = tracked(
        format!("review-viewed:{}", file.path),
        div()
            .id(SharedString::from(format!("{prefix}-ring:{}", file.path)))
            .relative()
            .flex_none()
            .size(zpx(20.))
            .rounded(zpx(3.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(edge.opacity(0.7)))
            .child(
                div()
                    .size(zpx(10.))
                    .rounded_full()
                    .border_1()
                    .border_color(if viewed { t.ok } else { t.ink_4 })
                    .when(viewed, |d| d.bg(t.ok)),
            )
            .on_click({
                let weak = ctx.weak.clone();
                move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |tab, cx| tab.set_viewed(&toggle, !viewed, cx));
                }
            }),
    );
    tracked(
        id.clone(),
        row(SharedString::from(id), Tier::Compact, cx)
            .gap(zpx(8.))
            .pl(zpx(8.))
            .pr(zpx(6.))
            .when(selected, |r| r.bg(t.accent_soft))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .when(viewed, |d| d.opacity(0.55))
                    .child(glyph_cell(ch, color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .child(name),
                    )
                    .when(!file.binary, |d| d.child(counts(file, &t))),
            )
            .when(count > 0, |r| {
                r.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .px(zpx(6.))
                        .rounded_full()
                        .border_1()
                        .border_color(t.edge)
                        .gap(zpx(2.))
                        .typed(Type::Meta)
                        .tabular()
                        .text_color(t.ink_2)
                        .child(icon(Key::Comment, IconSize::Xs))
                        .child(count.to_string()),
                )
            })
            .child(ring)
            .on_click(act(ctx.weak, move |tab, _, cx| tab.select(&pick, cx))),
    )
    .into_any_element()
}

fn error_text(message: &str, t: &Tokens) -> AnyElement {
    div()
        .p(zpx(16.))
        .typed(Type::Body)
        .text_color(t.bad_ink)
        .child(message.to_string())
        .into_any_element()
}

/// `TabStrip`: `Files N`, and `Plan done/total` once the implement session names a plan.
fn strip(
    count: usize,
    plan: Option<String>,
    showing: Showing,
    weak: &WeakEntity<ReviewTab>,
    t: &Tokens,
) -> impl IntoElement {
    let (ink, ink_dim, panel_2) = (t.ink, t.ink_dim, t.panel_2);
    let tab = |key: &'static str, label: String, count: Option<String>, to: Showing| {
        let id = format!("review-tab:{key}");
        let active = showing == to;
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .flex()
                .gap(zpx(4.))
                .px(zpx(8.))
                .py(zpx(4.))
                .rounded(zpx(6.))
                .typed(Type::Ui)
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .map(|d| match active {
                    true => d.bg(panel_2).text_color(ink),
                    false => d.text_color(ink_dim).hover(move |s| s.text_color(ink)),
                })
                .child(label)
                .children(count.map(|c| div().tabular().text_color(ink_dim).child(c)))
                .on_click(act(weak, move |tab, _, cx| tab.show(to, cx))),
        )
    };
    let plan = plan.map(|label| {
        let (name, count) = match label.split_once(' ') {
            Some((name, count)) => (name.to_string(), Some(count.to_string())),
            None => (label, None),
        };
        tab("plan", name, count, Showing::Plan)
    });
    div()
        .h(zpx(36.))
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(6.))
        .px(zpx(10.))
        .border_b_1()
        .border_color(t.edge)
        .bg(t.panel)
        .child(tab(
            "files",
            "Files".into(),
            Some(count.to_string()),
            Showing::Files,
        ))
        .children(plan)
}

/// The plan doc's name, which opens it in the Library with this project to go back to.
fn plan_link(
    path: String,
    from: Option<String>,
    nav: WeakEntity<Navigation>,
    t: &Tokens,
) -> impl IntoElement {
    let ink = t.ink;
    let (title, label) = (path.clone(), plan::stem(&path).to_string());
    tracked(
        "review-plan-doc",
        div()
            .id("review-plan-doc")
            .relative()
            .min_w_0()
            .truncate()
            .cursor_pointer()
            .text_color(t.ink_2)
            .hover(move |s| s.text_color(ink).underline())
            .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
            .on_click(move |_, window, cx| {
                let _ = nav.update(cx, |n, cx| {
                    n.show_doc(path.clone(), from.clone(), window, cx)
                });
            })
            .child(label),
    )
}

/// `closeReview`: back to the chat.
fn back(nav: gpui::WeakEntity<crate::navigation::Navigation>, t: &Tokens) -> impl IntoElement {
    let (ink, ink_dim) = (t.ink, t.ink_dim);
    tracked(
        "review-back",
        div()
            .id("review-back")
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(2.))
            .cursor_pointer()
            .typed(Type::Ui)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(ink_dim)
            .hover(move |s| s.text_color(ink))
            .on_click(move |_, _, cx| {
                let _ = nav.update(cx, super::close);
            })
            .child(icon(Key::ChevronLeft, IconSize::Sm))
            .child("Chat"),
    )
}
