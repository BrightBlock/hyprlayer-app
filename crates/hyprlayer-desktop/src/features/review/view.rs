//! The review tab's layout: `ReviewHeader`, `FileTree` and `DiffPane`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Action, Anchor, AnyElement, App, Context, Div, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, anchored, div,
    list, relative,
};
use gpui_component::Sizable as _;
use gpui_component::tooltip::Tooltip;
use hyprlayer_core::review::diff::ReviewFile;
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_models::FileChangeKind;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::badge::{Tone, soft as badge, tag};
use hyprlayer_ui::button::{Look, Scale, Variant, button, sm, web_button};
use hyprlayer_ui::checkbox::checkbox;
use hyprlayer_ui::cursor;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::input::{Enter, Escape, Input, InputState, MoveDown};
use hyprlayer_ui::rows::{Tier, row};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{Pick, segmented, segmented_with};
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::keyboard::Area;
use super::model::{self, Chip, GroupBy, GroupKind, basename, dirname};
use super::slots::{act, item};
use super::{ReviewTab, Showing, coverage};
use crate::effects::{self, Effect};
use crate::features::changes::{self, ship};
use crate::list::changed_span;
use crate::navigation::Navigation;
use crate::plan_doc as plan;
use crate::state::DiffMode;

const PATH_BASIS: f32 = 80.0;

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
        .child(tracked("review-message", div().relative().child(text)))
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
        self.follow_focus(window, cx);
        let on_line = self.mark_line(window, cx);
        if let Some(diff) = self.shown_diff(cx) {
            diff.update(cx, |d, _| d.paint_cursor(on_line));
        }
        let weak = cx.weak_entity();
        let root = self.bind_keys(div(), cx);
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
                Some(cards) => self.plan_view(&cards, &weak, window, cx),
                None => match plan_tab.and_then(|p| p.error.as_ref()) {
                    Some(e) => error_text(&e.message, &t),
                    None => loading(&t),
                },
            },
            Some(review) if review.files.files.is_empty() => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .children(self.above(&weak, window, cx))
                .child(empty("No changes yet", &t))
                .into_any_element(),
            Some(review) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(self.tree(review, &weak, window, cx))
                .child(self.pane_view(review, &weak, window, cx))
                .into_any_element(),
        };
        root.size_full()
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
    fn above(&self, weak: &WeakEntity<ReviewTab>, window: &Window, cx: &App) -> Option<AnyElement> {
        let t = tokens(cx);
        (!self.placed.above.is_empty()).then(|| {
            div()
                .id("review-above")
                .min_h_0()
                .when(self.shown_diff(cx).is_some(), |d| {
                    d.flex_none().max_h(relative(0.4))
                })
                .overflow_y_scroll()
                .track_scroll(&self.keys.above_scroll)
                .border_b_1()
                .border_color(t.edge)
                .bg(t.surface_2.opacity(0.4))
                .px(zpx(16.))
                .pt(zpx(10.))
                .pb(zpx(12.))
                .flex()
                .flex_col()
                .gap(zpx(8.))
                .children(self.placed.above.iter().map(|i| {
                    div()
                        .max_w(zpx(520.))
                        .child(item(self, weak, i, window, cx))
                }))
                .into_any_element()
        })
    }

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
                    .child(badge(
                        "Not delivered · Resend",
                        Tone::Bad,
                        Ground::Panel,
                        &t,
                    ))
                    .when(!delivering, |d| {
                        d.on_click(act(weak, |tab, _, cx| tab.resend(cx)))
                    }),
            )
            .into_any_element(),
            Chip::Shipped(n) => {
                badge(format!("Shipped · PR #{n}"), Tone::Ok, Ground::Panel, &t).into_any_element()
            }
            Chip::ChangesRequested { fixing } => badge(
                if fixing {
                    format!("Changes requested · {label} is fixing")
                } else {
                    "Changes requested".into()
                },
                Tone::Warn,
                Ground::Panel,
                &t,
            )
            .into_any_element(),
            Chip::Approved => badge("Approved", Tone::Ok, Ground::Panel, &t).into_any_element(),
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
                            Ground::Panel,
                            cx,
                        ))
                        .when(busy, |b| b.opacity(0.5).cursor_default())
                        .when(!busy, |b| {
                            b.on_click(act(weak, |tab, _, cx| {
                                tab.mark_all_viewed(cx);
                            }))
                        }),
                    ))
                })
                .child(
                    div()
                        .flex_none()
                        .typed(Type::Meta)
                        .tabular()
                        .text_color(t.ink_dim)
                        .child(format!("{seen} / {total} viewed")),
                )
                .child(
                    div()
                        .flex_1()
                        .max_w(zpx(112.))
                        .h(zpx(4.))
                        .rounded(zpx(3.))
                        .bg(t.panel_2)
                        .child(div().h_full().w(relative(pct)).rounded(zpx(3.)).bg(t.ink)),
                )
        });
        let submit = tracked(
            "review-submit",
            sm(button(
                "review-submit",
                "Submit review",
                Variant::Ghost,
                Ground::Panel,
                cx,
            ))
            .when(unsent > 0, |b| {
                b.child(badge(unsent.to_string(), Tone::Dim, Ground::Panel, &t))
            })
            .when(blocked, |b| b.opacity(0.5).cursor_default())
            .when(!blocked, |b| {
                b.on_click(act(weak, |tab, window, cx| {
                    tab.open_submit(window, cx);
                }))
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
                        .child(crate::format::plural(total, "file"))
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
                    .flex_wrap()
                    .items_center()
                    .gap_x(zpx(12.))
                    .gap_y(zpx(8.))
                    .child(
                        div()
                            .min_w_0()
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
                            .children(chip.map(|c| {
                                tracked("review-status", div().relative().flex_none().child(c))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_grow_1()
                            .items_center()
                            .justify_end()
                            .gap(zpx(12.))
                            .children(progress.map(|p| p.flex_grow_1().justify_end()))
                            .child(div().flex_none().relative().child(submit).children(
                                self.submit.as_ref().map(|s| {
                                    div().absolute().right_0().top_full().child(
                                        hyprlayer_ui::popover::layer(
                                            hyprlayer_ui::popover::Layer::Page,
                                            anchored()
                                                .anchor(Anchor::TopRight)
                                                .snap_to_window()
                                                .child(
                                                    div()
                                                        .mt(zpx(4.))
                                                        .child(s.render(self, weak, cx)),
                                                ),
                                        ),
                                    )
                                }),
                            ))
                            .children(
                                changes::ship_for(&self.ws, cx)
                                    .filter(|(_, gate)| !gate.live_pr)
                                    .and_then(|_| {
                                        ship::ship_button(
                                            "review-ship",
                                            &self.ws,
                                            Variant::Primary,
                                            cx,
                                        )
                                    })
                                    .map(|b| div().flex_none().child(b)),
                            ),
                    ),
            )
            .child(sub)
            .into_any_element()
    }

    pub(super) fn workstream(&self, cx: &App) -> Option<WorkstreamView> {
        cx.try_global::<crate::services::Services>()
            .and_then(|s| s.workstream(&self.ws, cx))
    }

    fn plan_view(
        &self,
        cards: &[coverage::PhaseCard],
        weak: &WeakEntity<ReviewTab>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let at = self.chip_here(cx);
        let cursor = coverage::ChipCursor {
            at,
            bright: self.keys.focus.is_focused(window),
        };
        coverage::render(cards, &cursor, self, weak, cx)
    }

    pub(super) fn open_effect(&self, file: &ReviewFile, cx: &App) -> Option<Effect> {
        let editor = (file.change != FileChangeKind::Deleted)
            .then(|| self.open_in.read(cx).default_editor())
            .flatten()?;
        Some(Effect::OpenPath {
            path: Path::new(&self.workstream(cx)?.item.worktree_path).join(&file.path),
            app: editor.open_with.clone(),
        })
    }

    fn open_button(&self, file: &ReviewFile, cx: &App) -> Option<AnyElement> {
        let effect = self.open_effect(file, cx)?;
        Some(
            tracked(
                "review-open-file",
                sm(button(
                    "review-open-file",
                    "Open",
                    Variant::Ghost,
                    Ground::Surface,
                    cx,
                ))
                .on_click(move |_, _, cx| effects::run(effect.clone(), cx)),
            )
            .into_any_element(),
        )
    }

    fn tree(
        &self,
        review: &ReviewView,
        weak: &WeakEntity<ReviewTab>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let viewed: Rc<HashSet<String>> =
            Rc::new(self.viewed(cx).into_iter().map(str::to_string).collect());
        let threads = self.threads(review, cx);
        let open = Rc::new(model::open_counts(&threads, &review.notes));
        let selected = self.current(cx).map(|(_, f)| f.path.clone());
        let needle = self.needle(cx);
        let bright = self.bright(Area::Files, window, cx);
        let matches =
            |f: &&ReviewFile| needle.is_empty() || f.path.to_lowercase().contains(&needle);
        let file_index: HashMap<&str, usize> = review
            .files
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.path.as_str(), i))
            .collect();
        let changed_set: HashSet<&str> = review
            .changed_since_round
            .iter()
            .map(String::as_str)
            .collect();
        let changed: Vec<&ReviewFile> = review
            .files
            .files
            .iter()
            .filter(|f| changed_set.contains(f.path.as_str()))
            .filter(matches)
            .collect();
        let mut rows: Vec<TreeRow> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        if !changed.is_empty() {
            keys.push("changed-title".into());
            rows.push(TreeRow::ChangedTitle);
            for f in &changed {
                if let Some(&idx) = file_index.get(f.path.as_str()) {
                    keys.push(format!("changed:{}", f.path));
                    rows.push(TreeRow::ChangedFile(idx));
                }
            }
        }
        let (groups, toggle) = self.layout(cx);
        for group in groups {
            let files: Vec<&ReviewFile> = group.files.iter().copied().filter(matches).collect();
            // A filter drops the groups it empties; unfiltered, an empty task says so.
            if !needle.is_empty() && files.is_empty() {
                continue;
            }
            match group.kind {
                GroupKind::Folder => {
                    if let Some(title) = group.title {
                        keys.push(format!("folder:{title}"));
                        rows.push(TreeRow::FolderHeader(title));
                    }
                }
                GroupKind::Task => {
                    keys.push(format!("task:{}", group.key));
                    rows.push(TreeRow::TaskHeader {
                        key: group.key.clone(),
                        title: group.title,
                        detail: group.detail,
                    });
                }
            }
            if group.kind == GroupKind::Task && files.is_empty() {
                keys.push(format!("empty:{}", group.key));
                rows.push(TreeRow::EmptyTask(group.key));
            }
            for f in files {
                if let Some(&idx) = file_index.get(f.path.as_str()) {
                    keys.push(format!("file:{}", f.path));
                    rows.push(TreeRow::File(idx));
                }
            }
        }
        if rows.is_empty() {
            keys.push("no-match".into());
            rows.push(TreeRow::NoMatch);
        }
        {
            let mut prev = self.tree_keys.borrow_mut();
            if let Some((range, count)) = changed_span(&prev, &keys) {
                self.tree_list.splice(range, count);
                *prev = keys;
            }
        }
        self.reveal_file(cx);
        let rows = Rc::new(rows);
        let list_weak = weak.clone();
        let tree_view = list(self.tree_list.clone(), move |ix, _window, cx| {
            let t = tokens(cx);
            let Some(item) = rows.get(ix) else {
                return div().into_any_element();
            };
            match item {
                TreeRow::ChangedTitle => div()
                    .px(zpx(8.))
                    .pt(zpx(10.))
                    .pb(zpx(6.))
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink_2)
                    .child("Changed since your review")
                    .into_any_element(),
                TreeRow::FolderHeader(title) => div()
                    .px(zpx(8.))
                    .pt(zpx(10.))
                    .pb(zpx(4.))
                    .typed(Type::Meta)
                    .text_color(t.ink_4)
                    .truncate()
                    .child(title.clone())
                    .into_any_element(),
                TreeRow::TaskHeader { key, title, detail } => tracked_with(
                    || format!("review-group:{key}"),
                    div()
                        .relative()
                        .px(zpx(8.))
                        .pt(zpx(10.))
                        .pb(zpx(6.))
                        .child(
                            div()
                                .typed(Type::Ui)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink_2)
                                .truncate()
                                .children(title.clone()),
                        )
                        .children(detail.as_ref().map(|detail| {
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink_4)
                                .truncate()
                                .child(detail.clone())
                        })),
                )
                .into_any_element(),
                TreeRow::EmptyTask(key) => tracked_with(
                    || format!("review-group-empty:{key}"),
                    div()
                        .relative()
                        .pl(zpx(32.))
                        .pr(zpx(12.))
                        .pb(zpx(4.))
                        .typed(Type::Ui)
                        .text_color(t.ink_4)
                        .child("No code changes for this task."),
                )
                .into_any_element(),
                TreeRow::ChangedFile(idx) | TreeRow::File(idx) => {
                    let prefix = match item {
                        TreeRow::ChangedFile(_) => "review-changed",
                        _ => "review-file",
                    };
                    let Some(tab) = list_weak.upgrade() else {
                        return div().into_any_element();
                    };
                    let tab_ref = tab.read(cx);
                    let Some(file) = tab_ref.data(cx).and_then(|r| r.files.files.get(*idx)) else {
                        return div().into_any_element();
                    };
                    let ctx = RowCtx {
                        viewed: &viewed,
                        open: &open,
                        selected: selected.as_deref(),
                        cursor: matches!(item, TreeRow::File(_)).then_some(bright),
                        weak: &list_weak,
                    };
                    file_row(file, prefix, &ctx, cx)
                }
                TreeRow::NoMatch => div()
                    .px(zpx(8.))
                    .py(zpx(4.))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("No matching files")
                    .into_any_element(),
            }
        })
        .flex_1()
        .min_h_0()
        .px(zpx(4.))
        .pt(zpx(2.))
        .pb(zpx(10.));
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
                    Ground::Panel,
                    cx,
                ))
        });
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
                            .on_action({
                                let weak = weak.clone();
                                move |_: &Escape, window, cx| {
                                    let _ = weak.update(cx, |t, cx| {
                                        hyprlayer_ui::keys::spend(cx);
                                        t.leave_filter(false, window, cx)
                                    });
                                }
                            })
                            .capture_action(to_list::<MoveDown>(weak, &self.filter))
                            .capture_action(to_list::<Enter>(weak, &self.filter))
                            .child(
                                Input::new(&self.filter)
                                    .small()
                                    .appearance(false)
                                    .typed(Type::Body),
                            ),
                    ))
                    .children(toggle),
            )
            .child(tree_view)
            .on_mouse_down(MouseButton::Left, area_click(weak, Area::Files))
            .into_any_element()
    }

    fn pane_view(
        &self,
        review: &ReviewView,
        weak: &WeakEntity<ReviewTab>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let (Some(pane), Some((index, file))) = (&self.pane, self.current(cx)) else {
            return div().into_any_element();
        };
        let ordered = self.ordered(cx);
        let viewed = self.viewed(cx);
        let total = ordered.len();
        let is_viewed = viewed.contains(file.path.as_str());
        let all_viewed = total > 0 && ordered.iter().all(|f| viewed.contains(f.path.as_str()));
        let next = self.next_file(cx);
        let one_sided = self.one_sided();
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
        let pick: Pick = {
            let weak = weak.clone();
            Rc::new(move |v, _, cx| {
                let m = match v {
                    "unified" => DiffMode::Unified,
                    _ => DiffMode::Split,
                };
                let _ = weak.update(cx, |tab, cx| tab.choose_mode(m, cx));
            })
        };
        let shown = match mode {
            DiffMode::Unified => "unified",
            DiffMode::Split => "split",
        };
        let layouts = segmented_with(
            "review-mode",
            &[
                ("unified", "Unified", one_sided),
                ("split", "Side by side", one_sided),
            ],
            shown,
            pick,
            Ground::Surface,
            cx,
        );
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
            .min_h(zpx(40.))
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(8.))
            .px(zpx(16.))
            .py(zpx(6.))
            .border_b_1()
            .border_color(t.edge)
            .child(glyph_cell(ch, color))
            .child(
                div()
                    .flex_1()
                    .flex_basis(zpx(PATH_BASIS))
                    .min_w_0()
                    .truncate()
                    .typed(Type::Meta)
                    .child(name),
            )
            .when(!file.binary, |d| d.child(counts(file, &t)))
            .when(!open_notes.is_empty(), |d| {
                d.child(tag(
                    crate::format::plural(open_notes.len(), "note"),
                    Tone::Dim,
                    Ground::Surface,
                    &t,
                ))
            })
            .when(out_of_scope, |d| {
                d.child(tag("Outside plan scope", Tone::Accent, Ground::Surface, &t))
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
                    .child(checkbox(is_viewed, 14.0, cx))
                    .child("Viewed")
                    .on_click(act(weak, move |tab, _, cx| {
                        tab.set_viewed(&path, !is_viewed, cx)
                    })),
            ))
            .child(layouts);
        let above = self.above(weak, window, cx);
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
        let hover = t.accent_hover;
        let footer = tracked("review-pane-footer", div().relative())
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
                d.child(div().typed(Type::Ui).text_color(t.ink_dim).child(format!(
                    "All {} viewed.",
                    crate::format::plural(total, "file")
                )))
            })
            .when_some(next.filter(|_| !all_viewed), |d, next| {
                d.child(tracked(
                    "review-next",
                    web_button(
                        "review-next",
                        format!("Mark viewed, next: {}", basename(&next.path)),
                        Look::Primary,
                        Scale::Md,
                        cx,
                    )
                    .block()
                    .flex_shrink_1()
                    .min_w_0()
                    .truncate()
                    .tab_index(0)
                    .focus_visible(move |s| s.bg(hover))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(act(weak, |tab, _, cx| {
                        tab.viewed_next(cx);
                    })),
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
            .child(
                div()
                    .flex_1()
                    .when(self.shown_diff(cx).is_some(), |d| d.min_h_0())
                    .flex()
                    .flex_col()
                    .child(content),
            )
            .child(footer)
            .on_mouse_down(MouseButton::Left, area_click(weak, Area::Diff))
            .into_any_element()
    }
}

fn to_list<A: Action>(
    weak: &WeakEntity<ReviewTab>,
    filter: &Entity<InputState>,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let (weak, filter) = (weak.clone(), filter.clone());
    move |_, window, cx| {
        if !filter.read(cx).is_composing() {
            cx.stop_propagation();
            let _ = weak.update(cx, |t, cx| t.leave_filter(true, window, cx));
        }
    }
}

fn area_click(
    weak: &WeakEntity<ReviewTab>,
    area: Area,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let weak = weak.clone();
    move |_, _, cx| {
        let _ = weak.update(cx, |t, cx| {
            t.keys.area = area;
            cx.notify();
        });
    }
}

enum TreeRow {
    ChangedTitle,
    ChangedFile(usize),
    FolderHeader(String),
    TaskHeader {
        key: String,
        title: Option<String>,
        detail: Option<String>,
    },
    EmptyTask(String),
    File(usize),
    NoMatch,
}

struct RowCtx<'a> {
    viewed: &'a HashSet<String>,
    open: &'a HashMap<String, usize>,
    selected: Option<&'a str>,
    cursor: Option<bool>,
    weak: &'a WeakEntity<ReviewTab>,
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
    let ring = tracked_with(
        || format!("review-viewed:{}", file.path),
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
            .w_full()
            .gap(zpx(8.))
            .pl(zpx(8.))
            .pr(zpx(6.))
            .when(selected, |r| r.bg(t.cursor.wash))
            .children(ctx.cursor.filter(|_| selected).map(|bright| {
                cursor::bar(bright, &t)
                    .top(zpx(5.))
                    .bottom(zpx(5.))
                    .rounded(zpx(2.))
            }))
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
        let label = match count {
            Some(_) => format!("{label}\u{a0}"),
            None => label,
        };
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .flex()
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
