//! Archived worktrees (`ArchivedWorktreesPopover`, `archiveStatus.ts`): filter, restore (to a
//! new path when the old one is taken), keep, delete and purge merged, each confirm in-app.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, uniform_list, AnyElement, App, AppContext as _, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ListSizingBehavior, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    UniformListScrollHandle, WeakEntity, Window,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::runtime::workstreams::ArchivedPr;
use hyprlayer_server::rpc::ArchivedWorkstreamView;
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::navigation::{Navigation, Route};

const DAY_MS: f64 = 86_400_000.0;
const PURGE_WARN_DAYS: f64 = 7.0;
const ROW: &str = "archive-row";

/// `archiveStatus`: the purge countdown outranks the PR's outcome.
pub fn status(a: &ArchivedWorkstreamView) -> Option<String> {
    let days = (a.info.purge_in_ms / DAY_MS).ceil();
    if !a.info.kept && days <= PURGE_WARN_DAYS {
        return Some(if days <= 0.0 {
            "PURGES TODAY".into()
        } else {
            format!("PURGES IN {days}D")
        });
    }
    match a.info.pr {
        ArchivedPr::Merged { .. } => Some("MERGED".into()),
        ArchivedPr::NoPr | ArchivedPr::Closed { .. } => Some("ABANDONED".into()),
        ArchivedPr::Open { .. } | ArchivedPr::Unknown => None,
    }
}

fn merged(a: &ArchivedWorkstreamView) -> bool {
    matches!(a.info.pr, ArchivedPr::Merged { .. })
}

fn pr_ref(a: &ArchivedWorkstreamView) -> Option<String> {
    match a.info.pr {
        ArchivedPr::Merged { number } => Some(format!("PR #{number}")),
        ArchivedPr::Closed { number } => Some(format!("PR #{number} closed")),
        ArchivedPr::Open { number } => Some(format!("PR #{number} open")),
        _ => None,
    }
}

/// The header's `N · size`, hidden while the archive is empty, as Tauri's is.
fn header_meta(all: &[ArchivedWorkstreamView]) -> Option<String> {
    let total: f64 = all.iter().filter_map(|a| a.info.size_bytes).sum();
    (!all.is_empty()).then(|| format!("{} · {}", all.len(), size(Some(total)).unwrap_or_default()))
}

/// `formatBytes`: decimal units, and a value that rounds to 1000 of one unit shows as the next.
fn size(bytes: Option<f64>) -> Option<String> {
    const UNITS: [(f64, &str, usize); 4] = [
        (1e12, "TB", 1),
        (1e9, "GB", 1),
        (1e6, "MB", 0),
        (1e3, "KB", 0),
    ];
    let b = bytes?;
    let fixed = |(unit, _, digits): (f64, &str, usize)| format!("{:.*}", digits, b / unit);
    Some(match UNITS.iter().position(|&(unit, ..)| b >= unit) {
        // `max` also folds NaN and the empty sum's -0.0 into 0.
        None => format!("{} B", b.max(0.0).round() as u64),
        Some(at) => {
            let rolls = at > 0 && fixed(UNITS[at]).parse::<f64>().is_ok_and(|n| n >= 1000.0);
            let unit = UNITS[if rolls { at - 1 } else { at }];
            format!("{} {}", fixed(unit), unit.1)
        }
    })
}

/// `lossOnDelete`: what deleting would throw away.
fn loss(a: &ArchivedWorkstreamView) -> Option<String> {
    if !a.item.app_owns_worktree() || !a.archive_exists {
        return None;
    }
    match (a.info.uncommitted, a.info.unpushed) {
        (None, _) => Some("Its changes couldn't be checked.".into()),
        (Some(n), _) if n > 0 => Some(format!("{n} uncommitted files will be lost.")),
        (_, Some(n)) if n > 0 && a.info.deletes_branch && !merged(a) => {
            Some(format!("{n} unpushed commits will be lost."))
        }
        _ => None,
    }
}

pub struct ArchivePanel {
    nav: WeakEntity<Navigation>,
    filter: Entity<InputState>,
    merged_only: bool,
    scroll: UniformListScrollHandle,
    #[cfg(test)]
    built_rows: Cell<usize>,
    _subscriptions: Vec<Subscription>,
}

impl ArchivePanel {
    pub fn new(nav: WeakEntity<Navigation>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by branch or project"));
        filter.read(cx).focus_handle(cx).focus(window, cx);
        let changed = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            nav,
            filter,
            merged_only: false,
            scroll: UniformListScrollHandle::new(),
            #[cfg(test)]
            built_rows: Cell::new(0),
            _subscriptions: vec![changed],
        }
    }

    fn rows(&self, nav: &Navigation, cx: &App) -> Vec<ArchivedWorkstreamView> {
        let q = self.filter.read(cx).value().to_lowercase();
        nav.archived
            .read(cx)
            .last()
            .into_iter()
            .flatten()
            .filter(|a| !self.merged_only || merged(a))
            .filter(|a| {
                q.is_empty()
                    || a.item.branch.to_lowercase().contains(&q)
                    || a.item.project_path.to_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    }

    pub fn dump(&self, nav: &Navigation, cx: &App) -> Value {
        let all = nav.archived.read(cx).last().cloned().unwrap_or_default();
        let rows: Vec<Value> = self
            .rows(nav, cx)
            .iter()
            .map(|a| json!({ "id": a.item.id, "status": status(a), "kept": a.info.kept, "exists": a.archive_exists }))
            .collect();
        json!({
            "kind": "archive",
            "mergedOnly": self.merged_only,
            "meta": header_meta(&all),
            "rows": rows,
        })
    }

    fn row(
        &self,
        a: &ArchivedWorkstreamView,
        project: String,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = a.item.id.clone();
        let meta = [
            Some(project),
            pr_ref(a),
            a.info
                .uncommitted
                .filter(|n| *n > 0)
                .map(|_| "uncommitted work".to_string()),
            Some(if a.archive_exists {
                size(a.info.size_bytes).unwrap_or_default()
            } else {
                "files missing".into()
            }),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        let pending = !a.info.kept && (a.info.purge_in_ms / DAY_MS).ceil() <= PURGE_WARN_DAYS;
        let key = format!("archive:{id}");
        let label = if a.item.branch.is_empty() {
            a.item.title.clone()
        } else {
            a.item.branch.clone()
        };
        let nav_handle = self.nav.clone();
        let (restore_id, delete_id, keep_id) = (id.clone(), id.clone(), id.clone());
        let (n1, n2, n3) = (nav_handle.clone(), nav_handle.clone(), nav_handle);
        tracked(
            key.clone(),
            div()
                .id(SharedString::from(key))
                .group(ROW)
                .relative()
                .px(zpx(10.0))
                .py(zpx(6.0))
                .rounded(zpx(6.0))
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .when(pending, |el| el.opacity(0.75))
                .hover(move |s| s.bg(t.edge.opacity(0.5)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(6.0))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .typed(Type::Meta)
                                        .font_weight(FontWeight::MEDIUM)
                                        .group_hover(ROW, |s| s.font_weight(FontWeight::SEMIBOLD))
                                        .text_color(t.ink)
                                        .child(label),
                                )
                                .children(status(a).map(|s| {
                                    div()
                                        .typed(Type::Tag)
                                        .px(zpx(4.0))
                                        .py(zpx(2.0))
                                        .rounded(zpx(3.0))
                                        .bg(t.panel_2)
                                        .text_color(t.ink_dim)
                                        .child(s)
                                })),
                        )
                        .child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink_4)
                                .truncate()
                                .child(meta),
                        ),
                )
                .when(pending, |el| {
                    el.child(tracked_with(
                        || format!("archive-keep:{}", a.item.id),
                        button(
                            SharedString::from(format!("archive-keep:{keep_id}")),
                            "Keep",
                            Variant::Subtle,
                            cx,
                        )
                        .typed(Type::UiSm)
                        .font_weight(FontWeight::SEMIBOLD)
                        .on_click(move |_, window, cx| {
                            let _ = n3.update(cx, |n, cx| n.keep_archived(&keep_id, window, cx));
                        }),
                    ))
                })
                .child(tracked_with(
                    || format!("archive-restore:{}", a.item.id),
                    button(
                        SharedString::from(format!("archive-restore:{restore_id}")),
                        "Restore",
                        Variant::Subtle,
                        cx,
                    )
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(!a.archive_exists, |el| el.opacity(0.4))
                    .when(a.archive_exists, |el| {
                        el.on_click(move |_, window, cx| {
                            let _ = n1.update(cx, |n, cx| {
                                n.restore_workstream(&restore_id, None, window, cx)
                            });
                        })
                    }),
                ))
                .child(tracked_with(
                    || format!("archive-delete:{}", a.item.id),
                    button(
                        SharedString::from(format!("archive-delete:{delete_id}")),
                        "Delete",
                        Variant::Subtle,
                        cx,
                    )
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .on_click(move |_, window, cx| {
                        let _ =
                            n2.update(cx, |n, cx| n.delete_archived_dialog(&delete_id, window, cx));
                    }),
                )),
        )
    }
    fn render_list(
        &self,
        all_empty: bool,
        rows: Vec<ArchivedWorkstreamView>,
        nav: Option<Entity<Navigation>>,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if rows.is_empty() {
            let q = self.filter.read(cx).value();
            let empty = if all_empty {
                "No archived worktrees.".to_string()
            } else if !q.is_empty() {
                format!("No matches for \"{q}\"")
            } else {
                "No merged worktrees.".into()
            };
            return div()
                .id("archive-rows")
                .max_h(zpx(420.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .p(zpx(12.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_4)
                        .child(empty),
                )
                .into_any_element();
        }
        let count = rows.len();
        let rows = Rc::new(rows);
        uniform_list(
            "archive-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let t = tokens(cx);
                #[cfg(test)]
                this.built_rows.set(this.built_rows.get() + range.len());
                range
                    .filter_map(|ix| rows.get(ix))
                    .map(|a| {
                        let project = nav
                            .as_ref()
                            .and_then(|n| n.read(cx).project(&a.item.project_path, cx))
                            .map(|p| p.mapped_name)
                            .unwrap_or_else(|| {
                                a.item
                                    .project_path
                                    .rsplit('/')
                                    .next()
                                    .unwrap_or_default()
                                    .to_string()
                            });
                        this.row(a, project, t, cx).into_any_element()
                    })
                    .collect()
            }),
        )
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .w_full()
        .max_h(zpx(420.0))
        .track_scroll(&self.scroll)
        .into_any_element()
    }
}

impl Render for ArchivePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(nav) = self.nav.upgrade() else {
            return div().into_any_element();
        };
        let all = nav
            .read(cx)
            .archived
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let rows = self.rows(nav.read(cx), cx);
        let list = self.render_list(all.is_empty(), rows, Some(nav), t, cx);
        let purgeable: Vec<String> = all
            .iter()
            .filter(|a| merged(a) && !a.info.kept)
            .map(|a| a.item.id.clone())
            .collect();
        let merged_only = self.merged_only;
        let close = self.nav.clone();
        div()
            .id("archive-backdrop")
            .size_full()
            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                if let Some(nav) = close.upgrade() {
                    nav.update(cx, |n, cx| n.close_overlay(window, cx));
                }
            })
            .child(tracked(
                "archive",
                div()
                    .id("archive")
                    .absolute()
                    .top(zpx(48.0))
                    .right(zpx(16.0))
                    .w(zpx(440.0))
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .p(zpx(10.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .typed(Type::Label)
                                    .text_color(t.ink)
                                    .child("ARCHIVED WORKTREES"),
                            )
                            .children(header_meta(&all).map(|meta| {
                                div().typed(Type::Meta).text_color(t.ink_dim).child(meta)
                            })),
                    )
                    .child(
                        div()
                            .px(zpx(10.0))
                            .pb(zpx(8.0))
                            .flex()
                            .gap(zpx(6.0))
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.filter)
                                        .placeholder_alpha(1.0)
                                        .typed(Type::Ui),
                                ),
                            )
                            .child(tracked(
                                "archive-merged",
                                button(
                                    "archive-merged",
                                    "Merged",
                                    if merged_only {
                                        Variant::Primary
                                    } else {
                                        Variant::Subtle
                                    },
                                    cx,
                                )
                                .typed(Type::UiSm)
                                .font_weight(FontWeight::SEMIBOLD)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.merged_only = !this.merged_only;
                                        cx.notify();
                                    },
                                )),
                            )),
                    )
                    .child(list)
                    .when(!purgeable.is_empty(), |el| {
                        let nav = self.nav.clone();
                        el.child(
                            div()
                                .p(zpx(10.0))
                                .border_t_1()
                                .border_color(t.edge)
                                .flex()
                                .justify_end()
                                .child(tracked(
                                    "archive-purge",
                                    button("archive-purge", "Purge merged", Variant::Subtle, cx)
                                        .typed(Type::UiSm)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .on_click(move |_, window, cx| {
                                            let ids = purgeable.clone();
                                            let _ = nav.update(cx, |n, cx| {
                                                n.purge_dialog(ids, window, cx)
                                            });
                                        }),
                                )),
                        )
                    }),
            ))
            .into_any_element()
    }
}

fn confirm(
    window: &mut Window,
    cx: &mut App,
    title: String,
    body: Option<String>,
    id: &'static str,
    label: &'static str,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let on_confirm = Rc::new(on_confirm);
    window.open_dialog(cx, move |dialog, window, cx| {
        let t = tokens(cx);
        let go = on_confirm.clone();
        sized(dialog, Size::Md, window)
            .title(hyprlayer_ui::dialog::title(title.clone()))
            .children(
                body.clone()
                    .map(|b| div().typed(Type::Body).text_color(t.ink_dim).child(b)),
            )
            .footer(
                div()
                    .w_full()
                    .flex()
                    .justify_end()
                    .gap(zpx(8.0))
                    .child(
                        button("dialog-cancel", "Cancel", Variant::Subtle, cx)
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(tracked(
                        id,
                        button(id, label, Variant::Danger, cx)
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                go(w, cx);
                            }),
                    )),
            )
    });
}

impl Navigation {
    pub fn refresh_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rpc(
            |c| async move { c.refresh_archived_workstreams().await },
            |this, result, _, cx| {
                if result.is_ok_and(|n| n > 0) {
                    this.archived.update(cx, |q, cx| q.invalidate(cx));
                }
            },
            window,
            cx,
        );
    }

    /// Restores, then opens its newest session's tab; an occupied path asks for another.
    pub fn restore_workstream(
        &mut self,
        id: &str,
        target: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (call_id, id) = (id.to_string(), id.to_string());
        self.rpc(
            move |c| async move {
                let view = c.restore_workstream(call_id.clone(), target).await?;
                let sessions = c.list_sessions(call_id).await.unwrap_or_default();
                Ok((view, sessions))
            },
            move |this, result, window, cx| match result {
                Ok((view, sessions)) => {
                    this.workstreams.update(cx, |q, cx| q.invalidate(cx));
                    this.archived.update(cx, |q, cx| q.invalidate(cx));
                    this.close_overlay(window, cx);
                    this.go(
                        Route::workstream(&view.item.project_path, &view.item.id),
                        cx,
                    );
                    if let Some(s) = sessions
                        .iter()
                        .max_by(|a, b| a.started_at.total_cmp(&b.started_at))
                    {
                        this.open_session_tab(s, cx);
                    }
                }
                Err(e) if e.code == "restore_target_occupied" => {
                    this.restore_target_dialog(&id, window, cx)
                }
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }

    fn restore_target_dialog(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let path = self
            .archived
            .read(cx)
            .last()
            .and_then(|l| {
                l.iter()
                    .find(|a| a.item.id == id)
                    .map(|a| format!("{}-restored", a.item.worktree_path))
            })
            .unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(path));
        let (nav, id) = (cx.entity(), id.to_string());
        let first = Rc::new(Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let (nav, input, id) = (nav.clone(), input.clone(), id.clone());
            sized(dialog, Size::Lg, window)
                .title(hyprlayer_ui::dialog::title("Restore to a new path"))
                .child(Input::new(&input).typed(Type::Meta))
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(
                            button("dialog-cancel", "Cancel", Variant::Subtle, cx)
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(tracked(
                            "restore-target-submit",
                            button("restore-target-submit", "Restore", Variant::Primary, cx)
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .on_click(move |_, w, cx| {
                                    let target = input.read(cx).value().trim().to_string();
                                    w.close_dialog(cx);
                                    nav.update(cx, |n, cx| {
                                        n.restore_workstream(&id, Some(target), w, cx)
                                    });
                                }),
                        )),
                )
        });
    }

    pub fn keep_archived(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = id.to_string();
        self.rpc(
            move |c| async move { c.keep_archived_workstream(id).await },
            |this, result, _, cx| match result {
                Ok(()) => this.archived.update(cx, |q, cx| q.invalidate(cx)),
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }

    pub fn delete_archived_dialog(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(a) = self
            .archived
            .read(cx)
            .last()
            .and_then(|l| l.iter().find(|a| a.item.id == id).cloned())
        else {
            return;
        };
        let (nav, id) = (cx.entity(), id.to_string());
        let warning = loss(&a);
        let label = if warning.is_some() {
            "Delete anyway"
        } else {
            "Delete"
        };
        confirm(
            window,
            cx,
            format!("Delete {}?", a.item.title),
            warning,
            "archive-delete-confirm",
            label,
            move |w, cx| nav.update(cx, |n, cx| n.delete_archived(&id, w, cx)),
        );
    }

    pub fn delete_archived(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = id.to_string();
        self.rpc(
            move |c| async move { c.delete_archived_workstream(id).await },
            |this, result, _, cx| match result {
                Ok(()) => this.archived.update(cx, |q, cx| q.invalidate(cx)),
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }

    pub fn purge_dialog(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let nav = cx.entity();
        let title = format!("Delete {} merged worktrees?", ids.len());
        confirm(
            window,
            cx,
            title,
            None,
            "archive-purge-confirm",
            "Delete",
            move |w, cx| {
                let ids = ids.clone();
                nav.update(cx, |n, cx| n.purge_archived(ids, w, cx))
            },
        );
    }

    pub fn purge_archived(
        &mut self,
        ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let n = ids.len();
        self.rpc(
            move |c| async move { c.purge_archived_workstreams(ids).await },
            move |this, result, _, cx| match result {
                Ok(report) => {
                    this.archived.update(cx, |q, cx| q.invalidate(cx));
                    if report.failed > 0 {
                        this.note(
                            format!("{} of {n} could not be deleted.", report.failed),
                            cx,
                        );
                    }
                }
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size, TestAppContext};
    use hyprlayer_core::runtime::workstreams::ArchiveInfo;
    use hyprlayer_models::Workstream;
    use hyprlayer_ui::theme;
    use hyprlayer_ui::track::Tracker;

    struct EmptyRoot;
    impl Render for EmptyRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct ListHost {
        panel: Entity<ArchivePanel>,
        rows: Vec<ArchivedWorkstreamView>,
    }

    impl Render for ListHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let t = tokens(cx);
            let list = self.panel.update(cx, |p, cx| {
                p.render_list(false, self.rows.clone(), None, t, cx)
            });
            div().w(px(440.)).flex().flex_col().child(list)
        }
    }

    fn sample_archived(n: usize) -> Vec<ArchivedWorkstreamView> {
        (0..n)
            .map(|i| {
                let item: Workstream = serde_json::from_value(json!({
                    "id": format!("ws-{i:03}"),
                    "projectPath": "/tmp/demo",
                    "title": format!("Workstream {i}"),
                    "slug": format!("workstream-{i:03}"),
                    "branch": format!("feat/workstream-{i:03}"),
                    "worktreePath": format!("/tmp/wt/{i:03}"),
                    "baseBranch": "main",
                    "worktreeMode": "isolated",
                    "stage": "implement",
                    "status": "archived",
                    "prNumber": null,
                    "createdAt": 1_760_000_000_000.0,
                    "updatedAt": 1_760_000_000_000.0,
                    "archivedAt": 1_760_000_000_000.0,
                }))
                .expect("workstream json");
                ArchivedWorkstreamView {
                    item,
                    archive_path: format!("/tmp/archive/{i:03}"),
                    archive_exists: true,
                    info: ArchiveInfo {
                        purge_in_ms: 20.0 * DAY_MS,
                        kept: false,
                        size_bytes: Some(1_048_576.0),
                        uncommitted: Some(0),
                        unpushed: Some(0),
                        deletes_branch: false,
                        pr: ArchivedPr::Merged {
                            number: i as u32 + 1,
                        },
                    },
                }
            })
            .collect()
    }

    #[gpui::test]
    fn archive_list_virtualizes_500_worktrees(cx: &mut TestAppContext) {
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| EmptyRoot);
        let (panel, host) = cx.update(|window, cx| {
            let panel = cx.new(|cx| ArchivePanel::new(WeakEntity::new_invalid(), window, cx));
            let host = cx.new(|_| ListHost {
                panel: panel.clone(),
                rows: sample_archived(500),
            });
            (panel, host)
        });

        cx.update(|_, cx| Tracker::clear(cx));
        panel.update(cx, |p, _| p.built_rows.set(0));
        cx.draw(point(px(0.), px(0.)), size(px(500.), px(600.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });

        let built = panel.read_with(cx, |p, _| p.built_rows.get());
        assert!(
            built > 0 && built < 25,
            "expected only visible rows for 500 archived worktrees, got {built}"
        );
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "archive:ws-000").is_some());
            assert!(Tracker::find(cx, "archive:ws-499").is_none());
        });
    }
}
