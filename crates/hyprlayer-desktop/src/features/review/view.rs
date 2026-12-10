//! The review tab's layout: `ReviewHeader`, `FileTree` and `DiffPane`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, deferred, div, list, relative, Anchor, AnyElement, App, Context, Div, FontWeight,
    Hsla, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::Sizable as _;
use hyprlayer_core::review::diff::ReviewFile;
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_models::FileChangeKind;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::badge::{soft as badge, tag, Tone};
use hyprlayer_ui::button::{button, sm, web_button, Look, Scale, Variant};
use hyprlayer_ui::checkbox::checkbox;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::input::Input;
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{segmented, segmented_with, Pick};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::model::{self, basename, dirname, Chip, GroupBy, GroupKind};
use super::slots::{act, item};
use super::{coverage, ReviewTab, Showing};
use crate::effects::{self, Effect};
use crate::features::changes::{self, ship};
use crate::list::changed_span;
use crate::navigation::Navigation;
use crate::plan_doc as plan;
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
                .child(self.pane_view(review, &weak, window, cx))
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
        cx.try_global::<crate::services::Services>()
            .and_then(|s| s.workstream(&self.ws, cx))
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
        let viewed: Rc<HashSet<String>> =
            Rc::new(self.viewed(cx).into_iter().map(str::to_string).collect());
        let threads = self.threads(review, cx);
        let open = Rc::new(model::open_counts(&threads, &review.notes));
        let selected = self.current(cx).map(|(_, f)| f.path.clone());
        let needle = self.filter.read(cx).value().trim().to_lowercase();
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
        let rows = Rc::new(rows);
        let list_weak = weak.clone();
        #[cfg(test)]
        let built = self.built_tree_rows.clone();
        let tree_view = list(self.tree_list.clone(), move |ix, _window, cx| {
            let t = tokens(cx);
            let Some(item) = rows.get(ix) else {
                return div().into_any_element();
            };
            #[cfg(test)]
            built.set(built.get() + 1);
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
                TreeRow::TaskHeader { key, title, detail } => tracked(
                    format!("review-group:{key}"),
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
                TreeRow::EmptyTask(key) => tracked(
                    format!("review-group-empty:{key}"),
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
                    .child(checkbox(is_viewed, 14.0, cx))
                    .child("Viewed")
                    .on_click(act(weak, move |tab, _, cx| {
                        tab.set_viewed(&path, !is_viewed, cx)
                    })),
            ))
            .child(layouts);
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
                .children(self.placed.above.iter().map(|i| {
                    div()
                        .max_w(zpx(520.))
                        .child(item(self, weak, i, window, cx))
                }))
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
        let hover = t.accent_hover;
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
                    web_button(
                        "review-next",
                        format!("Mark viewed, next: {}", basename(&next.path)),
                        Look::Primary,
                        Scale::Md,
                        cx,
                    )
                    .tab_index(0)
                    .focus_visible(move |s| s.bg(hover))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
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
        // Tauri parts the two with a text space, which a flex gap overshoots.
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size, AppContext as _, Entity, TestAppContext};
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::review::diff::ReviewFileList;
    use hyprlayer_models::review::ReviewStatus;
    use hyprlayer_ui::theme;
    use hyprlayer_ui::track::Tracker;

    use crate::connection::Connection;
    use crate::features::open_in::OpenIn;
    use crate::io::Io;
    use crate::navigation::ShellServices;

    struct EmptyRoot;
    impl Render for EmptyRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct TreeHost(Entity<ReviewTab>);
    impl Render for TreeHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let weak = self.0.downgrade();
            let tab = self.0.read(cx);
            let Some(review) = tab.data(cx) else {
                return div().into_any_element();
            };
            div()
                .size_full()
                .flex()
                .child(tab.tree(review, &weak, cx))
                .into_any_element()
        }
    }

    #[gpui::test]
    fn review_tree_virtualizes_500_files(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hl-review-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| EmptyRoot);
        let files: Vec<ReviewFile> = (0..500)
            .map(|i| ReviewFile {
                path: format!("src/mod-{:02}/file-{i:03}.rs", i / 25),
                old_path: None,
                change: FileChangeKind::Modified,
                additions: 3,
                deletions: 1,
                content_oid: format!("oid-{i:03}"),
                binary: false,
            })
            .collect();
        let review = ReviewView {
            id: "rev-1".into(),
            workstream_id: "ws-1".into(),
            status: ReviewStatus::InProgress,
            files: ReviewFileList {
                base: "main".into(),
                merge_base: None,
                base_resolved: true,
                files,
                additions: 1500,
                deletions: 500,
            },
            viewed: Vec::new(),
            comments: Vec::new(),
            notes: Vec::new(),
            rounds: Vec::new(),
            changed_since_round: Vec::new(),
        };
        let (tab, host) = cx.update(|window, cx| {
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let services = ShellServices {
                nav: WeakEntity::new_invalid(),
                connection: connection.clone(),
                io: io.clone(),
            };
            cx.set_global(services.clone());
            let open_in = cx.new(|cx| OpenIn::new(WeakEntity::new_invalid(), &connection, &io, cx));
            let review_entity = cx.new(|_| review);
            let tab = cx.new(|cx| {
                let mut t = ReviewTab::new("ws-1".into(), services, open_in, window, cx);
                t.test_review = Some(review_entity);
                t
            });
            let host = cx.new(|_| TreeHost(tab.clone()));
            (tab, host)
        });

        cx.update(|_, cx| Tracker::clear(cx));
        tab.update(cx, |t, _| t.built_tree_rows.set(0));
        cx.draw(point(px(0.), px(0.)), size(px(320.), px(600.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });

        let built = tab.read_with(cx, |t, _| t.built_tree_rows.get());
        assert!(
            built > 0 && built < 50,
            "expected only visible + overdraw rows for 500 review files, got {built}"
        );
        let dumped = tab.read_with(cx, |t, cx| {
            t.dump(cx)["files"].as_array().map(Vec::len).unwrap_or(0)
        });
        assert_eq!(dumped, 500, "dump() must enumerate all 500 review files");
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "review-file:src/mod-00/file-000.rs").is_some());
            assert!(Tracker::find(cx, "review-file:src/mod-19/file-499.rs").is_none());
        });

        // A second render and repeated ordered()/layout()/threads() calls reuse the memoized revision.
        cx.draw(point(px(0.), px(0.)), size(px(320.), px(600.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });
        let (layout_builds, thread_builds) = tab.read_with(cx, |t, cx| {
            let _ = t.ordered(cx);
            let _ = t.layout(cx);
            if let Some(r) = t.data(cx) {
                let _ = t.threads(r, cx);
                let _ = t.thread_by_root(r, "missing", cx);
            }
            let memo = t.memo.borrow();
            (memo.layout_builds, memo.thread_builds)
        });
        assert_eq!(
            layout_builds, 1,
            "layout/ordered must build once per ReviewView revision"
        );
        assert_eq!(
            thread_builds, 1,
            "group_threads must build once per ReviewView revision"
        );
    }
}
