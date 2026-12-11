//! Archived worktrees (`ArchivedWorktreesPopover`, `archiveStatus.ts`): filter, restore (to a
//! new path when the old one is taken), keep, delete and purge merged, each confirm in-app.

use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, px, uniform_list, AnyElement, App, AppContext as _, Context, Entity, FocusHandle,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, ListSizingBehavior,
    ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, UniformListScrollHandle, WeakEntity, Window,
};
use gpui_component::dialog::DialogId;
use gpui_component::WindowExt as _;
use hyprlayer_core::runtime::workstreams::ArchivedPr;
use hyprlayer_server::rpc::ArchivedWorkstreamView;
use hyprlayer_ui::button::{bare, button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::icon::{icon, spinner, Key, Size as IconSize};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::note;
use hyprlayer_ui::popover;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{self, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::error::UiError;
use crate::format::{basename, compact_age_at, now_ms, plural};
use crate::navigation::{Navigation, Overlay, Route};

const DAY_MS: f64 = 86_400_000.0;
const PURGE_WARN_DAYS: f64 = 7.0;
const ROW: &str = "archive-row";
/// Restore and Delete, 24px each with a 4px gap: every row's actions line up.
const ACTIONS_W: f32 = 52.0;
pub const WIDTH: f32 = 440.0;
/// `CHROME_PX + STATUS_BAR_HEIGHT`: the window header, the caret gap, the panel's header, filter
/// row, footer and margin, and the status bar. The list scrolls within what is left.
const CHROME: f32 = 40.0 + 10.0 + 38.0 + 38.0 + 43.0 + 8.0 + 34.0;
/// The title bar, the gap under the gear and the status bar: the panel ends above the last.
const AROUND: f32 = 40.0 + 10.0 + 34.0;
/// About ten rows. Tauri lets the list grow to the window; here it stops sooner, on purpose.
const LIST_MAX_H: f32 = 420.0;

fn days_to_purge(a: &ArchivedWorkstreamView) -> f64 {
    (a.info.purge_in_ms / DAY_MS).ceil().max(0.0)
}

fn purge_pending(a: &ArchivedWorkstreamView) -> bool {
    !a.info.kept && days_to_purge(a) <= PURGE_WARN_DAYS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Merged,
    Abandoned,
    Purge,
    Neutral,
}

fn tone(a: &ArchivedWorkstreamView) -> Tone {
    if purge_pending(a) {
        return Tone::Purge;
    }
    match a.info.pr {
        ArchivedPr::Merged { .. } => Tone::Merged,
        ArchivedPr::NoPr | ArchivedPr::Closed { .. } => Tone::Abandoned,
        ArchivedPr::Open { .. } | ArchivedPr::Unknown => Tone::Neutral,
    }
}

/// `archiveStatus`: the purge countdown outranks the PR's outcome.
pub fn status(a: &ArchivedWorkstreamView) -> Option<String> {
    match tone(a) {
        Tone::Purge => Some(match days_to_purge(a) {
            0.0 => "PURGES TODAY".into(),
            days => format!("PURGES IN {days}d"),
        }),
        Tone::Merged => Some("MERGED".into()),
        Tone::Abandoned => Some("ABANDONED".into()),
        Tone::Neutral => None,
    }
}

fn merged(a: &ArchivedWorkstreamView) -> bool {
    matches!(a.info.pr, ArchivedPr::Merged { .. })
}

fn purgeable(a: &ArchivedWorkstreamView) -> bool {
    merged(a) && !a.info.kept
}

/// The branch, or the title of a folder workstream, which has none.
fn label(a: &ArchivedWorkstreamView) -> &str {
    if a.item.branch.is_empty() {
        &a.item.title
    } else {
        &a.item.branch
    }
}

fn pr_ref(a: &ArchivedWorkstreamView) -> Option<String> {
    match a.info.pr {
        ArchivedPr::Merged { number } => Some(format!("PR #{number}")),
        ArchivedPr::Closed { number } => Some(format!("PR #{number} closed")),
        ArchivedPr::Open { number } => Some(format!("PR #{number} open")),
        _ => None,
    }
}

/// `filterArchived`: the branch or the project's name, and Merged only.
fn matches(a: &ArchivedWorkstreamView, project: &str, query: &str, merged_only: bool) -> bool {
    let q = query.trim().to_lowercase();
    (!merged_only || merged(a))
        && (q.is_empty()
            || label(a).to_lowercase().contains(&q)
            || project.to_lowercase().contains(&q))
}

/// The row's second line: project, PR, uncommitted work about to purge, age, size.
fn meta_line(a: &ArchivedWorkstreamView, project: &str, now: f64) -> String {
    let uncommitted = purge_pending(a) && a.info.uncommitted.is_some_and(|n| n > 0);
    [
        Some(project.to_string()),
        pr_ref(a),
        uncommitted.then(|| "uncommitted work".to_string()),
        a.item.archived_at.map(|at| compact_age_at(at, now)),
        if a.archive_exists {
            size(a.info.size_bytes)
        } else {
            Some("files missing".into())
        },
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

fn total_bytes<'a>(rows: impl IntoIterator<Item = &'a ArchivedWorkstreamView>) -> f64 {
    rows.into_iter().filter_map(|a| a.info.size_bytes).sum()
}

/// The header's `N · size`, hidden while the archive is empty, as Tauri's is.
fn header_meta(all: &[ArchivedWorkstreamView]) -> Option<String> {
    (!all.is_empty()).then(|| {
        format!(
            "{} · {}",
            all.len(),
            size(Some(total_bytes(all))).unwrap_or_default()
        )
    })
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
        (None, _) => Some(
            "Its files couldn't be checked for uncommitted work, so anything there would be lost."
                .into(),
        ),
        (Some(n), _) if n > 0 => Some(format!(
            "It has {} with uncommitted changes, which will be lost.",
            plural(n, "file")
        )),
        (_, Some(n)) if n > 0 && a.info.deletes_branch && !merged(a) => Some(format!(
            "It has {}, which will be lost.",
            plural(n, "unpushed commit")
        )),
        _ => None,
    }
}

/// `DeleteConfirm`'s account of what goes.
fn delete_what(a: &ArchivedWorkstreamView) -> String {
    if !a.item.app_owns_worktree() {
        "It has no worktree of its own, so this removes only the record and its agent history."
            .into()
    } else if !a.archive_exists {
        "Its files are already gone, so this removes the record and its agent history.".into()
    } else {
        let size = size(a.info.size_bytes)
            .map(|s| format!(" ({s})"))
            .unwrap_or_default();
        let branch = if a.info.deletes_branch {
            " and its branch"
        } else {
            ""
        };
        format!("Deletes the archived worktree{size}{branch}, with its agent history.")
    }
}

/// One Purge merged run. The server purges a batch in one call and reports only at the end,
/// so the panel sends one id at a time and counts each answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Purge {
    queue: Vec<(String, f64)>,
    at: usize,
    freed: f64,
    failed: usize,
}

impl Purge {
    fn new<'a>(rows: impl IntoIterator<Item = &'a ArchivedWorkstreamView>) -> Self {
        Self {
            queue: rows
                .into_iter()
                .map(|a| (a.item.id.clone(), a.info.size_bytes.unwrap_or(0.0)))
                .collect(),
            at: 0,
            freed: 0.0,
            failed: 0,
        }
    }

    fn current(&self) -> Option<&str> {
        self.queue.get(self.at).map(|(id, _)| id.as_str())
    }

    fn queued(&self, id: &str) -> bool {
        self.queue
            .get(self.at + 1..)
            .is_some_and(|rest| rest.iter().any(|(q, _)| q == id))
    }

    /// Records the current archive's outcome and moves on; the id comes back when it went.
    fn record(&mut self, deleted: bool) -> Option<String> {
        let (id, bytes) = self.queue.get(self.at).cloned()?;
        self.at += 1;
        if deleted {
            self.freed += bytes;
            Some(id)
        } else {
            self.failed += 1;
            None
        }
    }

    fn progress(&self) -> String {
        let total = self.queue.len();
        let step = (self.at + 1).min(total);
        match size(Some(self.freed)).filter(|_| self.freed > 0.0) {
            Some(freed) => format!("Deleting {step} of {total} · {freed} freed"),
            None => format!("Deleting {step} of {total}…"),
        }
    }

    /// The finished run's line: "Deleted 4 · 240 MB freed · 1 could not be deleted".
    fn result(&self) -> String {
        let deleted = self.at - self.failed;
        [
            Some(format!("Deleted {deleted}")),
            size(Some(self.freed))
                .filter(|_| self.freed > 0.0)
                .map(|freed| format!("{freed} freed")),
            (self.failed > 0).then(|| format!("{} could not be deleted", self.failed)),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

/// What one row is doing, or waiting on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowWork {
    Idle,
    /// Another row's restore, delete or a purge holds every action.
    Locked,
    Restoring,
    Deleting,
    Keeping,
    Purging,
    Queued,
}

/// A confirm dialog of ours: `id` closes it and no other, and `open` turns false once it is gone.
struct Opened {
    id: DialogId,
    open: Rc<Cell<bool>>,
}

impl Opened {
    fn is_open(&self) -> bool {
        self.open.get()
    }
}

/// Lives in the dialog's builder, which gpui-component drops when the dialog goes.
struct Gone(Rc<Cell<bool>>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// What the archive is doing, held on `Navigation` so a reopened panel still shows it.
#[derive(Default)]
pub struct ArchiveWork {
    restoring: Option<String>,
    deleting: Option<String>,
    delete_error: Option<UiError>,
    delete_confirm: Option<Opened>,
    keeping: HashSet<String>,
    purge: Option<Purge>,
    /// The last purge, shown until the panel reopens, the filter changes or another action starts.
    purged: Option<Purge>,
    /// Deleted here: hidden at once, before the list re-reads without them.
    gone: HashSet<String>,
    error: Option<UiError>,
}

impl ArchiveWork {
    fn busy(&self) -> bool {
        self.restoring.is_some() || self.deleting.is_some() || self.purge.is_some()
    }

    fn row(&self, id: &str) -> RowWork {
        let purge = self.purge.as_ref();
        match () {
            _ if self.restoring.as_deref() == Some(id) => RowWork::Restoring,
            _ if self.deleting.as_deref() == Some(id) => RowWork::Deleting,
            _ if purge.and_then(Purge::current) == Some(id) => RowWork::Purging,
            _ if purge.is_some_and(|p| p.queued(id)) => RowWork::Queued,
            _ if self.keeping.contains(id) => RowWork::Keeping,
            _ if self.busy() => RowWork::Locked,
            _ => RowWork::Idle,
        }
    }

    pub fn clear_purged(&mut self) -> bool {
        self.purged.take().is_some()
    }

    fn shown(&self, all: &[ArchivedWorkstreamView]) -> Vec<ArchivedWorkstreamView> {
        all.iter()
            .filter(|a| !self.gone.contains(&a.item.id))
            .cloned()
            .collect()
    }
}

#[derive(Clone)]
struct ArchiveRow {
    view: ArchivedWorkstreamView,
    project: String,
    work: RowWork,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Ready,
    Busy,
    Off,
}

fn tone_colors(tone: Tone, t: Tokens) -> (Hsla, Hsla, Hsla) {
    match tone {
        Tone::Merged => (t.ok, t.ok, t.accent_ink),
        Tone::Purge => (t.warn, t.warn.opacity(0.22), t.warn_ink),
        Tone::Abandoned | Tone::Neutral => (t.ink_4, t.panel_2, t.ink_dim),
    }
}

/// A 24px icon action with its tooltip; busy turns its glyph into the spinner.
fn action(
    id: String,
    key: Key,
    tip: &'static str,
    danger: bool,
    act: Act,
    on: impl Fn(&mut Window, &mut App) + 'static,
    t: Tokens,
) -> AnyElement {
    let ink = if danger { t.bad_ink } else { t.ink_dim };
    let el = div()
        .id(SharedString::from(id.clone()))
        .size(zpx(24.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(3.0))
        .text_color(ink)
        .tooltip(track::tip(tip))
        .map(|el| match act {
            Act::Busy => el.child(spinner(IconSize::Sm, ink)),
            Act::Off => el.opacity(0.4).child(icon(key, IconSize::Sm)),
            Act::Ready => el
                .cursor_pointer()
                .hover(move |s| {
                    if danger {
                        s.bg(t.bad.opacity(0.1))
                    } else {
                        s.bg(t.edge.opacity(0.6)).text_color(t.ink)
                    }
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on(window, cx)
                })
                .child(icon(key, IconSize::Sm)),
        });
    tracked(id, el).into_any_element()
}

pub struct ArchivePanel {
    nav: WeakEntity<Navigation>,
    filter: Entity<InputState>,
    merged_only: bool,
    scroll: UniformListScrollHandle,
    list_focus: FocusHandle,
    active: usize,
    #[cfg(test)]
    built_rows: Cell<usize>,
    _subscriptions: Vec<Subscription>,
}

impl ArchivePanel {
    pub fn new(nav: WeakEntity<Navigation>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by branch or project"));
        filter.read(cx).focus_handle(cx).focus(window, cx);
        let changed = cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.active = 0;
                this.filter_changed(cx);
            }
        });
        Self {
            nav,
            filter,
            merged_only: false,
            scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle(),
            active: 0,
            #[cfg(test)]
            built_rows: Cell::new(0),
            _subscriptions: vec![changed],
        }
    }

    fn rows(&self, nav: &Navigation, cx: &App) -> Vec<ArchiveRow> {
        let q = self.filter.read(cx).value().to_string();
        let work = &nav.archive_work;
        work.shown(nav.archived.read(cx).last().map_or(&[], |l| l.as_slice()))
            .into_iter()
            .filter_map(|a| {
                let project = nav
                    .project(&a.item.project_path, cx)
                    .map(|p| p.mapped_name)
                    .unwrap_or_else(|| basename(&a.item.project_path).to_string());
                matches(&a, &project, &q, self.merged_only).then(|| ArchiveRow {
                    work: work.row(&a.item.id),
                    view: a,
                    project,
                })
            })
            .collect()
    }

    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(nav) = self.nav.upgrade() {
            nav.update(cx, |n, cx| {
                if n.archive_work.clear_purged() {
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    pub fn dump(&self, nav: &Navigation, cx: &App) -> Value {
        let all = nav
            .archive_work
            .shown(&nav.archived.read(cx).last().cloned().unwrap_or_default());
        let rows: Vec<Value> = self
            .rows(nav, cx)
            .iter()
            .map(|r| {
                let a = &r.view;
                json!({
                    "id": a.item.id,
                    "status": status(a),
                    "kept": a.info.kept,
                    "exists": a.archive_exists,
                    "work": format!("{:?}", r.work).to_lowercase(),
                })
            })
            .collect();
        json!({
            "kind": "archive",
            "mergedOnly": self.merged_only,
            "meta": header_meta(&all),
            "rows": rows,
            "purge": nav.archive_work.purge.as_ref().map(Purge::progress),
            "purged": nav.archive_work.purged.as_ref().map(Purge::result),
            "error": nav.archive_work.error.as_ref().map(|e| e.message.clone()),
        })
    }

    fn row(
        &self,
        r: &ArchiveRow,
        active: bool,
        now: f64,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let a = &r.view;
        let id = a.item.id.clone();
        let meta = meta_line(a, &r.project, now);
        let pending = purge_pending(a);
        let (dot, tag_bg, tag_ink) = tone_colors(tone(a), t);
        let key = format!("archive:{id}");
        let idle = r.work == RowWork::Idle;
        let restore = match r.work {
            RowWork::Restoring => Act::Busy,
            _ if idle && a.archive_exists => Act::Ready,
            _ => Act::Off,
        };
        let delete = match r.work {
            RowWork::Deleting | RowWork::Purging => Act::Busy,
            _ if idle => Act::Ready,
            _ => Act::Off,
        };
        let (n1, n2, n3) = (self.nav.clone(), self.nav.clone(), self.nav.clone());
        let (restore_id, delete_id, keep_id) = (id.clone(), id.clone(), id.clone());
        tracked(
            key.clone(),
            div()
                .id(SharedString::from(key))
                .group(ROW)
                .relative()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px(zpx(10.0))
                .py(zpx(6.0))
                .rounded(zpx(6.0))
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .when(pending, |el| el.opacity(0.75))
                .when(r.work == RowWork::Queued, |el| el.opacity(0.5))
                .when(active, |el| el.bg(t.edge.opacity(0.5)))
                .hover(move |s| s.bg(t.edge.opacity(0.5)))
                .child(div().flex_none().size(zpx(7.0)).rounded_full().bg(dot))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .min_w_0()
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
                                        .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                                        .text_color(t.ink)
                                        .child(label(a).to_string()),
                                )
                                .children(status(a).map(|s| {
                                    div()
                                        .flex_none()
                                        .typed(Type::Tag)
                                        .px(zpx(5.0))
                                        .py(zpx(2.0))
                                        .rounded(zpx(3.0))
                                        .bg(tag_bg)
                                        .text_color(tag_ink)
                                        .child(s)
                                })),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .typed(Type::Meta)
                                .text_color(t.ink_4)
                                .truncate()
                                .child(meta),
                        ),
                )
                .when(pending, |el| {
                    let keeping = r.work == RowWork::Keeping;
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
                        .when(keeping, |el| el.child(spinner(IconSize::Xs, t.ink_dim)))
                        .when(!idle, |el| el.opacity(0.5))
                        .when(idle, |el| {
                            el.on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                let _ =
                                    n3.update(cx, |n, cx| n.keep_archived(&keep_id, window, cx));
                            })
                        }),
                    ))
                })
                .child(
                    div()
                        .flex_none()
                        .w(zpx(ACTIONS_W))
                        .flex()
                        .justify_end()
                        .gap(zpx(4.0))
                        .child(action(
                            format!("archive-restore:{id}"),
                            Key::Restore,
                            if a.archive_exists {
                                "Restore"
                            } else {
                                "Its archived files are missing"
                            },
                            false,
                            restore,
                            move |window, cx| {
                                let _ = n1.update(cx, |n, cx| {
                                    n.restore_workstream(&restore_id, None, window, cx)
                                });
                            },
                            t,
                        ))
                        .child(action(
                            format!("archive-delete:{id}"),
                            Key::Trash,
                            "Delete",
                            true,
                            delete,
                            move |window, cx| {
                                let _ = n2.update(cx, |n, cx| {
                                    n.delete_archived_dialog(&delete_id, window, cx)
                                });
                            },
                            t,
                        )),
                ),
        )
    }

    fn empty(&self, all_empty: bool, t: Tokens, cx: &mut Context<Self>) -> AnyElement {
        let q = self.filter.read(cx).value().trim().to_string();
        let text = match () {
            _ if all_empty => "No archived worktrees.".to_string(),
            _ if !q.is_empty() => format!("No matches for \"{q}\""),
            _ => "No merged worktrees.".into(),
        };
        div()
            .id("archive-rows")
            .border_t_1()
            .border_color(t.edge)
            .px(zpx(12.0))
            .py(zpx(24.0))
            .flex()
            .justify_center()
            .gap(zpx(4.0))
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .child(tracked("archive-empty", div().child(text)))
            .when(!all_empty, |el| {
                el.child(tracked(
                    "archive-clear",
                    div()
                        .id("archive-clear")
                        .text_color(t.ink)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .child("Clear")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.merged_only = false;
                            this.filter.update(cx, |s, cx| s.set_value("", window, cx));
                            this.filter.read(cx).focus_handle(cx).focus(window, cx);
                            cx.notify();
                        })),
                ))
            })
            .into_any_element()
    }

    fn render_list(
        &self,
        rows: Vec<ArchiveRow>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = rows.len();
        let rows = Rc::new(rows);
        let active = self
            .list_focus
            .is_focused(window)
            .then_some(self.active.min(count.saturating_sub(1)));
        uniform_list(
            "archive-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let t = tokens(cx);
                let now = now_ms();
                #[cfg(test)]
                this.built_rows.set(this.built_rows.get() + range.len());
                range
                    .filter_map(|ix| rows.get(ix).map(|r| (ix, r)))
                    .map(|(ix, r)| {
                        this.row(r, active == Some(ix), now, t, cx)
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .w_full()
        .min_h_0()
        .track_scroll(&self.scroll)
        .into_any_element()
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.active = ix;
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// ArrowDown in the filter moves to the list.
    fn filter_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        if e.keystroke.key != "down" || m.alt || m.control || m.platform || m.shift {
            return;
        }
        let Some(nav) = self.nav.upgrade() else {
            return;
        };
        let count = self.rows(nav.read(cx), cx).len();
        if count == 0 {
            return;
        }
        self.list_focus.focus(window, cx);
        self.select(self.active.min(count - 1), cx);
        cx.stop_propagation();
    }

    /// `onRowKey`: arrows, Home and End move; Enter restores; Delete or Backspace asks to delete.
    fn list_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        if m.alt || m.control || m.platform || m.shift {
            return;
        }
        let Some(nav) = self.nav.upgrade() else {
            return;
        };
        let rows = self.rows(nav.read(cx), cx);
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let at = self.active.min(last);
        let row = &rows[at];
        let id = row.view.item.id.clone();
        match e.keystroke.key.as_str() {
            "down" => self.select((at + 1).min(last), cx),
            "up" if at == 0 => self.filter.read(cx).focus_handle(cx).focus(window, cx),
            "up" => self.select(at - 1, cx),
            "home" => self.select(0, cx),
            "end" => self.select(last, cx),
            "enter" if row.work == RowWork::Idle && row.view.archive_exists => {
                nav.update(cx, |n, cx| n.restore_workstream(&id, None, window, cx))
            }
            "delete" | "backspace" if row.work == RowWork::Idle => {
                nav.update(cx, |n, cx| n.delete_archived_dialog(&id, window, cx))
            }
            "enter" | "delete" | "backspace" => {}
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for ArchivePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(nav) = self.nav.upgrade() else {
            return div().into_any_element();
        };
        let (loaded, all, rows, work_busy, progress, purged, error) = {
            let n = nav.read(cx);
            let listed = n.archived.read(cx).last().cloned();
            let all = n.archive_work.shown(listed.as_deref().unwrap_or_default());
            (
                listed.is_some(),
                all,
                self.rows(n, cx),
                n.archive_work.busy(),
                n.archive_work.purge.as_ref().map(Purge::progress),
                n.archive_work
                    .purged
                    .as_ref()
                    .map(|p| (p.result(), p.failed > 0)),
                n.archive_work.error.clone(),
            )
        };
        self.active = self.active.min(rows.len().saturating_sub(1));
        let list = match () {
            _ if !loaded => div().into_any_element(),
            _ if rows.is_empty() => self.empty(all.is_empty(), t, cx),
            _ => self.render_list(rows, window, cx),
        };
        let purge_ids: Vec<String> = all
            .iter()
            .filter(|a| purgeable(a))
            .map(|a| a.item.id.clone())
            .collect();
        let can_purge = !purge_ids.is_empty() && !work_busy;
        let merged_only = self.merged_only;
        let rem = window.rem_size();
        // `100dvh`: the window less the client-side frame's shadow, which Linux draws inside it.
        let sides = gpui_component::window_paddings(window);
        let viewport =
            window.viewport_size() - gpui::size(sides.left + sides.right, sides.top + sides.bottom);
        let list_max_h = (viewport.height - zpx(CHROME).to_pixels(rem))
            .min(zpx(LIST_MAX_H).to_pixels(rem))
            .max(px(0.));
        let has_footer = !all.is_empty() || purged.is_some();
        tracked(
            "archive",
            popover::panel(cx)
                .id("archive")
                .p_0()
                .w(zpx(WIDTH))
                .max_w(viewport.width - zpx(16.0).to_pixels(rem))
                // An error note takes its room from the list, not from below the footer.
                .max_h(viewport.height - zpx(AROUND).to_pixels(rem))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex_none()
                        .px(zpx(12.0))
                        .pt(zpx(12.0))
                        .pb(zpx(10.0))
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap(zpx(12.0))
                        .child(
                            div()
                                .typed(Type::Label)
                                .text_color(t.ink)
                                .child("ARCHIVED WORKTREES"),
                        )
                        .children(header_meta(&all).map(|meta| {
                            tracked(
                                "archive-meta",
                                div().typed(Type::Meta).text_color(t.ink_dim).child(meta),
                            )
                        })),
                )
                .child(
                    div()
                        .flex_none()
                        .px(zpx(12.0))
                        .pb(zpx(10.0))
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .capture_key_down(cx.listener(Self::filter_key))
                                .child(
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.merged_only = !this.merged_only;
                                this.active = 0;
                                this.filter_changed(cx);
                            })),
                        )),
                )
                .children(error.map(|e| {
                    let nav = self.nav.clone();
                    div().flex_none().px(zpx(12.0)).pb(zpx(10.0)).child(tracked(
                        "archive-error",
                        note::dismissible(
                            "archive-error-dismiss",
                            e.message,
                            e.remedy,
                            move |_, _, cx| {
                                let _ = nav.update(cx, |n, cx| {
                                    n.archive_work.error = None;
                                    cx.notify();
                                });
                            },
                            cx,
                        ),
                    ))
                }))
                // Taffy sizes a column from its items' flex bases, which ignore their max
                // height: as the panel's own child, the list's basis (every row) stretched the
                // panel to the window. This box's basis is its capped content.
                .child(tracked(
                    "archive-list",
                    div()
                        .id("archive-list")
                        .min_h_0()
                        .max_h(list_max_h)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .track_focus(&self.list_focus)
                        .on_key_down(cx.listener(Self::list_key))
                        .child(list),
                ))
                .when(has_footer, |el| {
                    let nav = self.nav.clone();
                    el.child(tracked(
                        "archive-footer",
                        div()
                            .flex_none()
                            .px(zpx(12.0))
                            .py(zpx(9.0))
                            .border_t_1()
                            .border_color(t.edge)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(zpx(8.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(6.0))
                                    .when_some(progress, |el, progress| {
                                        el.child(spinner(IconSize::Sm, t.ink_dim)).child(tracked(
                                            "archive-purge-progress",
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .typed(Type::Meta)
                                                .text_color(t.ink_dim)
                                                .child(progress),
                                        ))
                                    })
                                    .when_some(purged, |el, (line, partial)| {
                                        el.child(tracked(
                                            "archive-purge-result",
                                            div()
                                                .min_w_0()
                                                .typed(Type::Meta)
                                                .text_color(if partial {
                                                    t.warn
                                                } else {
                                                    t.ink_dim
                                                })
                                                .child(line),
                                        ))
                                    }),
                            )
                            .child(tracked(
                                "archive-purge",
                                button("archive-purge", "Purge merged", Variant::Subtle, cx)
                                    .typed(Type::UiSm)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(!can_purge, |el| el.opacity(0.5).cursor_default())
                                    .when(can_purge, |el| {
                                        el.on_click(move |_, window, cx| {
                                            let ids = purge_ids.clone();
                                            let _ = nav.update(cx, |n, cx| {
                                                n.purge_dialog(ids, window, cx)
                                            });
                                        })
                                    }),
                            )),
                    ))
                }),
        )
        .into_any_element()
    }
}

struct Confirm {
    title: String,
    body: Vec<(String, bool)>,
    id: &'static str,
    label: &'static str,
    /// Stays open, busy, until the work ends: a failure shows in it.
    holds: bool,
}

fn confirm(
    nav: Entity<Navigation>,
    c: Confirm,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) -> Opened {
    let on_confirm = Rc::new(on_confirm);
    let c = Rc::new(c);
    let open = Rc::new(Cell::new(true));
    let gone = Gone(open.clone());
    let id = hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        let _ = &gone;
        let t = tokens(cx);
        let go = on_confirm.clone();
        let (busy, error) = {
            let work = &nav.read(cx).archive_work;
            if c.holds {
                (work.deleting.is_some(), work.delete_error.clone())
            } else {
                (false, None)
            }
        };
        let holds = c.holds;
        let clear = nav.clone();
        sized(dialog, Size::Md, window)
            // Escape, the backdrop and X wait for the delete too, as Cancel does.
            .close_button(!busy)
            .on_cancel(move |_, _, _| !busy)
            .title(hyprlayer_ui::dialog::title(c.title.clone()))
            .children(c.body.iter().map(|(text, bad)| {
                div()
                    .typed(Type::Body)
                    .text_color(if *bad { t.bad_ink } else { t.ink_2 })
                    .child(text.clone())
            }))
            .children(error.map(|e| {
                tracked(
                    "archive-delete-error",
                    note::dismissible(
                        "archive-delete-error-dismiss",
                        e.message,
                        e.remedy,
                        move |_, _, cx| {
                            clear.update(cx, |n, cx| {
                                n.archive_work.delete_error = None;
                                cx.notify();
                            })
                        },
                        cx,
                    ),
                )
            }))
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
                            .when(busy, |el| el.opacity(0.5).cursor_default())
                            .when(!busy, |el| el.on_click(|_, w, cx| w.close_dialog(cx))),
                    )
                    .child(tracked(
                        c.id,
                        if busy {
                            bare(c.id, Variant::Danger, cx)
                                .opacity(0.6)
                                .cursor_default()
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .child(spinner(IconSize::Sm, t.bad_ink))
                                .child(c.label)
                        } else {
                            button(c.id, c.label, Variant::Danger, cx)
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .on_click(move |_, w, cx| {
                                    if !holds {
                                        w.close_dialog(cx);
                                    }
                                    go(w, cx);
                                })
                        },
                    )),
            )
    });
    Opened { id, open }
}

impl Navigation {
    /// In the panel while it is open, as Tauri's `ErrorNote`; a toast otherwise.
    fn archive_failed(&mut self, error: UiError, cx: &mut Context<Self>) {
        if matches!(self.overlay, Some(Overlay::Archive(_))) {
            log::warn!("{}: {}", error.code, error.message);
            self.archive_work.error = Some(error);
            cx.notify();
        } else {
            self.fail(&error, cx);
        }
    }

    /// In the panel's footer while it is open; a toast otherwise.
    fn purge_done(&mut self, done: Purge, cx: &mut Context<Self>) {
        match () {
            _ if matches!(self.overlay, Some(Overlay::Archive(_))) => {
                self.archive_work.purged = Some(done)
            }
            _ if done.failed > 0 => self.fail(
                &UiError {
                    code: "purge_incomplete".into(),
                    message: done.result(),
                    remedy: None,
                },
                cx,
            ),
            _ => self.note(done.result(), cx),
        }
    }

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
        if self.archive_work.restoring.is_some() {
            return;
        }
        self.archive_work.restoring = Some(id.to_string());
        self.archive_work.error = None;
        self.archive_work.purged = None;
        cx.notify();
        let (call_id, id) = (id.to_string(), id.to_string());
        self.rpc(
            move |c| async move {
                let view = c.restore_workstream(call_id.clone(), target).await?;
                let sessions = c.list_sessions(call_id).await.unwrap_or_default();
                Ok((view, sessions))
            },
            move |this, result, window, cx| {
                this.archive_work.restoring = None;
                match result {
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
                    Err(e) => this.archive_failed(e, cx),
                }
                cx.notify();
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
        let first = Rc::new(std::cell::Cell::new(true));
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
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
        if !self.archive_work.keeping.insert(id.to_string()) {
            return;
        }
        self.archive_work.purged = None;
        cx.notify();
        let (call_id, id) = (id.to_string(), id.to_string());
        self.rpc(
            move |c| async move { c.keep_archived_workstream(call_id).await },
            move |this, result, _, cx| {
                this.archive_work.keeping.remove(&id);
                match result {
                    Ok(()) => this.archived.update(cx, |q, cx| q.invalidate(cx)),
                    Err(e) => this.archive_failed(e, cx),
                }
                cx.notify();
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
        self.archive_work.delete_error = None;
        let (nav, id) = (cx.entity(), id.to_string());
        let warning = loss(&a);
        let c = Confirm {
            title: format!("Delete {}?", label(&a)),
            label: if warning.is_some() {
                "Delete anyway"
            } else {
                "Delete"
            },
            body: std::iter::once((delete_what(&a), false))
                .chain(warning.map(|w| (w, true)))
                .collect(),
            id: "archive-delete-confirm",
            holds: true,
        };
        let opened = confirm(nav.clone(), c, window, cx, move |w, cx| {
            nav.update(cx, |n, cx| n.delete_archived(&id, w, cx))
        });
        self.archive_work.delete_confirm = Some(opened);
    }

    /// Deletes while its confirm shows the spinner; it closes on success and shows a failure, or
    /// the panel does once the confirm is gone.
    pub fn delete_archived(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.archive_work.deleting.is_some() {
            return;
        }
        self.archive_work.deleting = Some(id.to_string());
        self.archive_work.delete_error = None;
        self.archive_work.purged = None;
        cx.notify();
        let (call_id, id) = (id.to_string(), id.to_string());
        self.rpc(
            move |c| async move { c.delete_archived_workstream(call_id).await },
            move |this, result, window, cx| {
                this.archive_work.deleting = None;
                let confirm = this
                    .archive_work
                    .delete_confirm
                    .take()
                    .filter(Opened::is_open);
                match (result, confirm) {
                    (Ok(()), confirm) => {
                        this.archive_work.gone.insert(id);
                        this.archived.update(cx, |q, cx| q.invalidate(cx));
                        if let Some(c) = confirm {
                            window.close_dialog_by_id(c.id, cx);
                        }
                    }
                    (Err(e), Some(c)) => {
                        this.archive_work.delete_error = Some(e);
                        this.archive_work.delete_confirm = Some(c);
                    }
                    (Err(e), None) => this.archive_failed(e, cx),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    pub fn purge_dialog(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.archived.read(cx).last().cloned().unwrap_or_default();
        let rows: Vec<&ArchivedWorkstreamView> =
            list.iter().filter(|a| ids.contains(&a.item.id)).collect();
        let dirty = rows
            .iter()
            .filter(|a| a.info.uncommitted.is_some_and(|n| n > 0))
            .count();
        let count = rows.len();
        let c = Confirm {
            title: format!(
                "Delete {} merged {} ({})?",
                count,
                if count == 1 { "worktree" } else { "worktrees" },
                size(Some(total_bytes(rows.iter().copied()))).unwrap_or_default()
            ),
            body: std::iter::once((
                "Their work is merged. Kept archives are left alone.".to_string(),
                false,
            ))
            .chain((dirty > 0).then(|| {
                let who = if dirty == 1 {
                    "1 of them has".to_string()
                } else {
                    format!("{dirty} of them have")
                };
                (
                    format!("{who} uncommitted changes, which will be lost."),
                    true,
                )
            }))
            .collect(),
            id: "archive-purge-confirm",
            label: if dirty > 0 { "Delete anyway" } else { "Delete" },
            holds: false,
        };
        let nav = cx.entity();
        confirm(nav.clone(), c, window, cx, move |w, cx| {
            let ids = ids.clone();
            nav.update(cx, |n, cx| n.purge_archived(ids, w, cx))
        });
    }

    /// Deletes each in turn, so the panel can count them down and free their size as they go.
    pub fn purge_archived(
        &mut self,
        ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.archive_work.purge.is_some() {
            return;
        }
        let list = self.archived.read(cx).last().cloned().unwrap_or_default();
        let purge = Purge::new(
            ids.iter()
                .filter_map(|id| list.iter().find(|a| &a.item.id == id)),
        );
        self.archive_work.purge = Some(purge);
        self.archive_work.purged = None;
        self.archive_work.error = None;
        cx.notify();
        self.purge_next(window, cx);
    }

    fn purge_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self
            .archive_work
            .purge
            .as_ref()
            .and_then(Purge::current)
            .map(str::to_string);
        let Some(id) = next else {
            self.archived.update(cx, |q, cx| q.invalidate(cx));
            if let Some(done) = self.archive_work.purge.take() {
                self.purge_done(done, cx);
            }
            cx.notify();
            return;
        };
        self.rpc(
            move |c| async move { c.purge_archived_workstreams(vec![id]).await },
            |this, result, window, cx| {
                match result {
                    Ok(report) => {
                        let went = this
                            .archive_work
                            .purge
                            .as_mut()
                            .and_then(|p| p.record(report.deleted > 0));
                        this.archive_work.gone.extend(went);
                        this.purge_next(window, cx);
                    }
                    Err(e) => {
                        this.archive_work.purge = None;
                        this.archived.update(cx, |q, cx| q.invalidate(cx));
                        this.archive_failed(e, cx);
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
    }
}

#[cfg(test)]
impl Navigation {
    /// Ends a purge that deleted every one of `rows`, as `purge_next` does.
    pub(crate) fn purged_all(&mut self, rows: &[ArchivedWorkstreamView], cx: &mut Context<Self>) {
        let mut run = Purge::new(rows);
        while run.record(true).is_some() {}
        self.archive_work
            .gone
            .extend(rows.iter().map(|a| a.item.id.clone()));
        self.purge_done(run, cx);
    }

    pub(crate) fn archive_error(&mut self, message: &str, cx: &mut Context<Self>) {
        self.archive_failed(
            UiError {
                code: "test".into(),
                message: message.into(),
                remedy: None,
            },
            cx,
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::{point, px, size as gsize, TestAppContext};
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
        rows: Vec<ArchiveRow>,
    }

    impl Render for ListHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let list = self
                .panel
                .update(cx, |p, cx| p.render_list(self.rows.clone(), window, cx));
            div().w(px(440.)).flex().flex_col().child(list)
        }
    }

    pub(crate) fn archived(
        i: usize,
        branch: &str,
        pr: ArchivedPr,
        bytes: f64,
    ) -> ArchivedWorkstreamView {
        let item: Workstream = serde_json::from_value(json!({
            "id": format!("ws-{i:03}"),
            "projectPath": "/tmp/demo",
            "title": format!("Workstream {i}"),
            "slug": format!("workstream-{i:03}"),
            "branch": branch,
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
                size_bytes: Some(bytes),
                uncommitted: Some(0),
                unpushed: Some(0),
                deletes_branch: false,
                pr,
            },
        }
    }

    fn sample_archived(n: usize) -> Vec<ArchiveRow> {
        (0..n)
            .map(|i| ArchiveRow {
                view: archived(
                    i,
                    &format!("feat/workstream-{i:03}"),
                    ArchivedPr::Merged {
                        number: i as u32 + 1,
                    },
                    1_048_576.0,
                ),
                project: "demo".into(),
                work: RowWork::Idle,
            })
            .collect()
    }

    #[test]
    fn purge_counts_down_and_frees_what_went() {
        let rows = [
            archived(1, "a", ArchivedPr::Merged { number: 1 }, 56e6),
            archived(2, "b", ArchivedPr::Merged { number: 2 }, 44e6),
            archived(3, "c", ArchivedPr::Merged { number: 3 }, 10e6),
        ];
        let mut p = Purge::new(&rows);
        assert_eq!(p.current(), Some("ws-001"));
        assert_eq!(p.progress(), "Deleting 1 of 3…");
        assert!(p.queued("ws-003") && !p.queued("ws-001"));
        assert_eq!(p.record(true).as_deref(), Some("ws-001"));
        assert_eq!(p.progress(), "Deleting 2 of 3 · 56 MB freed");
        assert_eq!(p.record(false), None);
        assert_eq!(p.record(true).as_deref(), Some("ws-003"));
        assert_eq!(p.current(), None);
        assert_eq!(p.record(true), None, "a finished run records nothing");
        assert_eq!(p.progress(), "Deleting 3 of 3 · 66 MB freed");
        assert_eq!(
            p.result(),
            "Deleted 2 · 66 MB freed · 1 could not be deleted"
        );
        let mut all = Purge::new(&rows);
        while all.record(true).is_some() {}
        assert_eq!(all.result(), "Deleted 3 · 110 MB freed");
    }

    #[test]
    fn a_running_action_locks_every_other_row() {
        let rows = [
            archived(1, "a", ArchivedPr::Merged { number: 1 }, 1.0),
            archived(2, "b", ArchivedPr::Merged { number: 2 }, 1.0),
        ];
        let mut work = ArchiveWork::default();
        assert_eq!(work.row("ws-001"), RowWork::Idle);
        work.keeping.insert("ws-002".into());
        assert_eq!(work.row("ws-002"), RowWork::Keeping);
        assert_eq!(work.row("ws-001"), RowWork::Idle, "a keep locks nothing");
        work.restoring = Some("ws-001".into());
        assert_eq!(work.row("ws-001"), RowWork::Restoring);
        assert_eq!(work.row("ws-009"), RowWork::Locked);
        work.restoring = None;
        work.deleting = Some("ws-002".into());
        assert_eq!(work.row("ws-002"), RowWork::Deleting);
        work.deleting = None;
        work.purge = Some(Purge::new(&rows));
        assert_eq!(work.row("ws-001"), RowWork::Purging);
        assert_eq!(work.row("ws-002"), RowWork::Queued);
        assert_eq!(work.row("ws-009"), RowWork::Locked);
        work.gone.insert("ws-001".into());
        assert_eq!(work.shown(&rows).len(), 1, "a purged row leaves at once");
    }

    #[test]
    fn status_meta_and_filter_follow_tauri() {
        let mut a = archived(1, "feature/long", ArchivedPr::Merged { number: 7 }, 56e6);
        assert_eq!(status(&a).as_deref(), Some("MERGED"));
        assert!(matches(&a, "hyprlayer-app", "HYPRLAYER", true));
        assert!(matches(&a, "x", " long ", false));
        assert!(!matches(&a, "x", "nope", false));
        a.info.pr = ArchivedPr::NoPr;
        assert!(
            !matches(&a, "x", "", true),
            "Merged only drops an abandoned one"
        );
        assert_eq!(status(&a).as_deref(), Some("ABANDONED"));
        a.info.uncommitted = Some(2);
        let now = 1_760_000_000_000.0 + 3.0 * DAY_MS;
        assert_eq!(
            meta_line(&a, "app", now),
            "app · 3d · 56 MB",
            "uncommitted shows only near purge"
        );
        a.info.purge_in_ms = 2.5 * DAY_MS;
        assert_eq!(status(&a).as_deref(), Some("PURGES IN 3d"));
        assert_eq!(
            meta_line(&a, "app", now),
            "app · uncommitted work · 3d · 56 MB"
        );
        a.info.purge_in_ms = -1.0;
        assert_eq!(status(&a).as_deref(), Some("PURGES TODAY"));
        a.info.kept = true;
        assert_eq!(status(&a).as_deref(), Some("ABANDONED"));
        a.archive_exists = false;
        assert_eq!(meta_line(&a, "app", now), "app · 3d · files missing");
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
        cx.draw(point(px(0.), px(0.)), gsize(px(500.), px(600.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });

        let built = panel.read_with(cx, |p, _| p.built_rows.get());
        assert!(
            built > 0 && built < 25,
            "expected only visible rows for 500 archived worktrees, got {built}"
        );
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "archive:ws-000").is_some());
            assert!(Tracker::find(cx, "archive-restore:ws-000").is_some());
            assert!(Tracker::find(cx, "archive:ws-499").is_none());
        });
    }

    /// A long branch truncates and its actions keep the same right edge as a short one's.
    #[gpui::test]
    fn long_branch_keeps_actions_in_place(cx: &mut TestAppContext) {
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| EmptyRoot);
        let long = "feature/table-now-column-width-details-closing-itself-and-then-some-more-921b";
        let rows = vec![
            ArchiveRow {
                view: archived(0, "feat/a", ArchivedPr::Merged { number: 1 }, 1e6),
                project: "demo".into(),
                work: RowWork::Idle,
            },
            ArchiveRow {
                view: archived(1, long, ArchivedPr::Merged { number: 2 }, 1e6),
                project: "demo".into(),
                work: RowWork::Idle,
            },
        ];
        let host = cx.update(|window, cx| {
            let panel = cx.new(|cx| ArchivePanel::new(WeakEntity::new_invalid(), window, cx));
            cx.new(|_| ListHost { panel, rows })
        });
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), gsize(px(500.), px(600.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });
        cx.update(|_, cx| {
            let edge = |id: &str| {
                let b = Tracker::find(cx, id).expect(id);
                b.origin.x + b.size.width
            };
            let (short, long) = (edge("archive-delete:ws-000"), edge("archive-delete:ws-001"));
            assert_eq!(short, long, "Delete sits at the same x on both rows");
            assert!(
                long <= px(440.),
                "Delete stays inside the 440px panel: {long:?}"
            );
            assert_eq!(
                edge("archive-restore:ws-000"),
                edge("archive-restore:ws-001")
            );
        });
    }
}
