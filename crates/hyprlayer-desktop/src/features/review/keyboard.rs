use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, Div, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, Pixels, ScrollHandle, Styled as _, Task, WeakEntity, Window, canvas, point, px,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::review::diff::ReviewFile;
use hyprlayer_core::runtime::reviews::ReviewComment;
use hyprlayer_models::review::ReviewCommentState;
use hyprlayer_ui::cursor;
use hyprlayer_ui::diff::{DiffView, Side, Spot};
use serde_json::{Value, json};

use super::model::{self, Compose, GroupBy, Item};
use super::{ReviewTab, Showing, deliver, slots};
use crate::effects;
use crate::keymap as keys;
use crate::state::DiffMode;

const COAST: Duration = Duration::from_millis(90);
const QUICK: Duration = Duration::from_millis(150);
const GAP: Pixels = px(12.);
const ROW: Pixels = px(28.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Area {
    #[default]
    Files,
    Diff,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    Note(String),
    Comment(String),
    Draft(Compose),
}

impl Stop {
    pub fn of(compose: &Compose) -> Self {
        match compose {
            Compose::Edit(id) => Self::Comment(id.clone()),
            other => Self::Draft(other.clone()),
        }
    }

    fn tag(&self) -> String {
        match self {
            Self::Note(id) => format!("note:{id}"),
            Self::Comment(id) => format!("comment:{id}"),
            Self::Draft(compose) => format!("draft:{}", compose.key()),
        }
    }
}

#[derive(Clone, Copy)]
enum Arrive {
    Change(bool),
    Comment(bool),
}

#[derive(Clone, PartialEq)]
enum Conversation {
    Note(String),
    Thread(String),
}

struct Head {
    row: usize,
    ord: usize,
    stop: Stop,
}

pub struct Keyboard {
    pub focus: FocusHandle,
    pub area: Area,
    at: Option<(Stop, usize)>,
    chase: Rc<Cell<bool>>,
    pub show_file: Cell<bool>,
    arriving: Option<Arrive>,
    coast: Option<Task<()>>,
    moved: Option<Instant>,
    gone: Vec<FocusHandle>,
    chip: usize,
    pub plan_scroll: ScrollHandle,
    pub above_scroll: ScrollHandle,
}

impl Keyboard {
    pub fn new(cx: &App) -> Self {
        Self {
            focus: cx.focus_handle(),
            area: Area::Files,
            at: None,
            chase: Rc::default(),
            show_file: Cell::new(true),
            arriving: None,
            coast: None,
            moved: None,
            gone: Vec::new(),
            chip: 0,
            plan_scroll: ScrollHandle::new(),
            above_scroll: ScrollHandle::new(),
        }
    }

    pub fn coasting(&self) -> bool {
        self.coast.is_some()
    }

    pub fn retire(&mut self, focus: FocusHandle) {
        self.gone.push(focus);
    }

    pub fn leave_file(&mut self) {
        self.at = None;
    }
}

fn nudge(handle: &ScrollHandle, item: Bounds<Pixels>) {
    let view = handle.bounds();
    let above = item.top() - view.top() - GAP;
    let below = item.bottom() - view.bottom() + GAP;
    let by = match above < px(0.) {
        true => above,
        false => below.min(above).max(px(0.)),
    };
    let at = handle.offset();
    let y = (at.y - by).clamp(-handle.max_offset().y, px(0.));
    handle.set_offset(point(at.x, y));
}

fn scroll_page(handle: &ScrollHandle, forward: bool) {
    let step = handle.bounds().size.height * 0.9;
    let at = handle.offset();
    let y = match forward {
        true => at.y - step,
        false => at.y + step,
    };
    handle.set_offset(point(at.x, y.clamp(-handle.max_offset().y, px(0.))));
}

fn moved(at: usize, forward: bool, by: usize, count: usize) -> usize {
    match forward {
        true => (at + by).min(count.saturating_sub(1)),
        false => at.saturating_sub(by),
    }
}

fn editable(c: &ReviewComment) -> bool {
    matches!(
        c.state,
        ReviewCommentState::Pending | ReviewCommentState::Saved
    )
}

macro_rules! on {
    ($el:expr, $cx:expr, $($action:ident => $run:expr),* $(,)?) => {
        $el$(.on_action($cx.listener(|tab, _: &keys::$action, window, cx| {
            let run: fn(&mut ReviewTab, &mut Window, &mut Context<ReviewTab>) = $run;
            run(tab, window, cx)
        })))*
    };
}

impl ReviewTab {
    pub(super) fn bind_keys(&self, el: Div, cx: &mut Context<Self>) -> Div {
        let el = el
            .key_context(keys::When::Review.context())
            .track_focus(&self.keys.focus);
        on!(el, cx,
            ReviewDown => |t, _, cx| t.arrow(true, cx),
            ReviewUp => |t, _, cx| t.arrow(false, cx),
            ReviewLeft => |t, _, cx| t.leave_side(cx),
            ReviewRight => |t, _, cx| t.enter_side(cx),
            ReviewPageDown => |t, _, cx| t.page(true, cx),
            ReviewPageUp => |t, _, cx| t.page(false, cx),
            ReviewFirst => |t, _, cx| t.edge(false, cx),
            ReviewLast => |t, _, cx| t.edge(true, cx),
            ReviewNextFile => |t, _, cx| t.step(true, cx),
            ReviewPrevFile => |t, _, cx| t.step(false, cx),
            ReviewNextChange => |t, _, cx| t.next_change(true, cx),
            ReviewPrevChange => |t, _, cx| t.next_change(false, cx),
            ReviewNextComment => |t, _, cx| t.next_comment(true, cx),
            ReviewPrevComment => |t, _, cx| t.next_comment(false, cx),
            ReviewOpen => |t, w, cx| t.open_here(w, cx),
            ReviewFilter => |t, w, cx| t.focus_filter(w, cx),
            ReviewComment => |t, w, cx| t.comment_here(w, cx),
            ReviewReply => |t, w, cx| t.reply_here(w, cx),
            ReviewEdit => |t, w, cx| t.edit_here(w, cx),
            ReviewDelete => |t, w, cx| t.delete_here(w, cx),
            ReviewResolve => |t, _, cx| t.resolve_here(cx),
            ReviewViewedNext => |t, _, cx| t.viewed_next(cx),
            ReviewViewed => |t, _, cx| t.toggle_viewed(cx),
            ReviewViewedAll => |t, _, cx| t.mark_all_viewed(cx),
            ReviewSubmit => |t, w, cx| t.open_submit(w, cx),
            ReviewSend => |t, w, cx| t.send_here(w, cx),
            ReviewVerdictNext => |t, _, cx| t.step_verdict(true, cx),
            ReviewVerdictPrev => |t, _, cx| t.step_verdict(false, cx),
            ReviewResend => |t, _, cx| t.resend_undelivered(cx),
            ReviewLayout => |t, _, cx| t.toggle_layout(cx),
            ReviewGroupBy => |t, _, cx| t.toggle_group_by(cx),
            ReviewPlanTab => |t, _, cx| t.toggle_plan(cx),
            ReviewOpenFile => |t, _, cx| t.open_in_editor(cx),
            ReviewOpenPlan => |t, w, cx| t.open_plan_doc(w, cx),
            ReviewBack => |t, w, cx| t.step_back(w, cx),
            ReviewClose => |t, _, cx| t.close_review(cx),
            ReviewKeys => |_, w, cx| super::shortcuts::open(w, cx),
        )
    }

    pub(super) fn keep_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) || self.keys.gone.is_empty() {
            return;
        }
        if self.keys.gone.drain(..).any(|h| h.is_focused(window)) {
            self.refocus(window, cx);
        }
    }

    pub(super) fn refocus(&self, window: &mut Window, cx: &mut App) {
        let focus = self.keys.focus.clone();
        window.defer(cx, move |window, cx| focus.focus(window, cx));
    }

    pub(super) fn bright(&self, area: Area, window: &Window, cx: &App) -> bool {
        self.keys.area == area
            && (self.keys.focus.is_focused(window)
                || (area == Area::Diff
                    && self
                        .composers
                        .values()
                        .any(|c| c.input.read(cx).focus_handle(cx).is_focused(window))))
    }

    pub(super) fn mark(&self, stop: &Stop, window: &Window, cx: &App) -> Option<bool> {
        self.keys
            .at
            .as_ref()
            .filter(|(at, _)| at == stop)
            .map(|_| self.bright(Area::Diff, window, cx))
    }

    pub(super) fn mark_line(&self, window: &Window, cx: &App) -> Option<bool> {
        (self.keys.at.is_none()).then(|| self.bright(Area::Diff, window, cx))
    }

    pub(super) fn chaser(&self, weak: &WeakEntity<ReviewTab>) -> impl IntoElement + use<> {
        let (chase, weak) = (self.keys.chase.clone(), weak.clone());
        canvas(
            move |bounds, window, cx| {
                if chase.take() {
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |t, cx| t.bring(bounds, cx));
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    fn bring(&mut self, item: Bounds<Pixels>, cx: &mut Context<Self>) {
        match (self.showing, self.shown_diff(cx)) {
            (Showing::Plan, _) => nudge(&self.keys.plan_scroll, item),
            (Showing::Files, Some(diff)) => {
                diff.update(cx, |d, cx| {
                    d.bring_into_view(item);
                    cx.notify();
                });
            }
            (Showing::Files, None) => nudge(&self.keys.above_scroll, item),
        }
        cx.notify();
    }

    fn on_files(&self, cx: &App) -> bool {
        self.showing == Showing::Files && self.current(cx).is_some()
    }

    pub(super) fn needle(&self, cx: &App) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }

    pub(super) fn walk<'a>(&self, cx: &'a App) -> (Vec<&'a ReviewFile>, Option<usize>) {
        let needle = self.needle(cx);
        let ordered = self.ordered(cx);
        let matching: Vec<&ReviewFile> = ordered
            .iter()
            .copied()
            .filter(|f| f.path.to_lowercase().contains(&needle))
            .collect();
        let files = match matching.is_empty() {
            true => ordered,
            false => matching,
        };
        let at = self
            .current(cx)
            .and_then(|(_, f)| files.iter().position(|o| o.path == f.path));
        (files, at)
    }

    pub(super) fn go(&mut self, path: &str, cx: &mut Context<Self>) {
        self.arrive_at(path, None, cx);
    }

    fn arrive_at(&mut self, path: &str, arriving: Option<Arrive>, cx: &mut Context<Self>) {
        self.keys.coast = None;
        self.keys.arriving = arriving;
        self.keys.show_file.set(true);
        self.selected = Some(path.to_string());
        self.follow(cx);
    }

    fn glide(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(path) {
            return;
        }
        let now = cx.background_executor().now();
        let quick = self
            .keys
            .moved
            .replace(now)
            .is_some_and(|at| now.duration_since(at) < QUICK);
        self.keys.arriving = None;
        self.keys.show_file.set(true);
        self.selected = Some(path.to_string());
        self.keys.coast = quick.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COAST).await;
                let _ = this.update(cx, |t, cx| {
                    t.keys.coast = None;
                    t.follow(cx);
                });
            })
        });
        self.follow(cx);
    }

    fn move_file(&mut self, to: impl Fn(Option<usize>, usize) -> usize, cx: &mut Context<Self>) {
        let (files, at) = self.walk(cx);
        if let Some(path) = files.get(to(at, files.len())).map(|f| f.path.clone()) {
            self.glide(&path, cx);
        }
    }

    pub(super) fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.on_files(cx) {
            return;
        }
        self.move_file(
            |at, n| match (at, forward) {
                (Some(ix), true) => (ix + 1) % n,
                (Some(ix), false) => (ix + n - 1) % n,
                (None, true) => 0,
                (None, false) => n - 1,
            },
            cx,
        );
    }

    pub(super) fn next_file<'a>(&self, cx: &'a App) -> Option<&'a ReviewFile> {
        let viewed = self.viewed(cx);
        let ordered = self.ordered(cx);
        let (index, _) = self.current(cx)?;
        let (files, at) = self.walk(cx);
        let near = match at {
            Some(ix) => model::next_unviewed(&files, ix, &viewed),
            None => files
                .iter()
                .copied()
                .find(|f| !viewed.contains(f.path.as_str())),
        };
        near.or_else(|| model::next_unviewed(&ordered, index, &viewed))
            .or_else(|| (ordered.len() > 1).then(|| ordered[(index + 1) % ordered.len()]))
    }

    fn toggle_viewed(&mut self, cx: &mut Context<Self>) {
        let Some((_, file)) = self.current(cx).filter(|_| self.on_files(cx)) else {
            return;
        };
        let path = file.path.clone();
        let viewed = self.viewed(cx).contains(path.as_str());
        self.set_viewed(&path, !viewed, cx);
    }

    pub(super) fn shown_diff(&self, cx: &App) -> Option<Entity<DiffView>> {
        (self.pane.as_ref()?.diff.clone()).filter(|_| !self.no_diff(cx))
    }

    fn thread_stops(&self, root: &str, outdated: bool, cx: &App) -> Vec<Stop> {
        let Some(thread) = self
            .data(cx)
            .and_then(|r| self.thread_by_root(r, root, cx))
            .filter(|_| !self.folds(root, outdated, cx))
        else {
            return vec![Stop::Comment(root.to_string())];
        };
        let reply = Compose::Reply(root.to_string());
        let draft = self.composers.contains_key(&reply);
        std::iter::once(thread.root)
            .chain(thread.replies)
            .map(|c| Stop::Comment(c.id.clone()))
            .chain(draft.then_some(Stop::Draft(reply)))
            .collect()
    }

    fn item_stops(&self, item: &Item, cx: &App) -> Vec<Stop> {
        match item {
            Item::Composer(c) => vec![Stop::Draft(c.clone())],
            Item::Thread { root, outdated, .. } => self.thread_stops(root, *outdated, cx),
            Item::Note {
                id,
                replies,
                outdated,
            } => {
                let note = Stop::Note(id.clone());
                if self.note_folds(id, *outdated, cx) {
                    return vec![note];
                }
                let compose = Compose::Note(id.clone());
                let draft = self.composers.contains_key(&compose);
                std::iter::once(note)
                    .chain(replies.iter().flat_map(|root| {
                        let outdated = self
                            .comment(root, cx)
                            .is_some_and(|c| c.current_line.is_none());
                        self.thread_stops(root, outdated, cx)
                    }))
                    .chain(draft.then_some(Stop::Draft(compose)))
                    .collect()
            }
        }
    }

    fn comment<'a>(&self, id: &str, cx: &'a App) -> Option<&'a ReviewComment> {
        self.data(cx)?.comments.iter().find(|c| c.id == id)
    }

    fn items_at(&self, diff: Option<&DiffView>, row: usize) -> Vec<Item> {
        let (Some(diff), Some(pane)) = (diff, &self.pane) else {
            return self.placed.above.clone();
        };
        diff.blocks_under(row)
            .into_iter()
            .filter_map(|id| pane.slots.iter().find(|(_, slot)| slot.entity_id() == id))
            .filter_map(|(key, _)| self.placed.slots.get(key))
            .flatten()
            .cloned()
            .collect()
    }

    fn items_here(&self, cx: &App) -> Vec<Item> {
        let diff = self.shown_diff(cx);
        let diff = diff.as_ref().map(|d| d.read(cx));
        self.items_at(diff, diff.and_then(DiffView::cursor_row).unwrap_or(0))
    }

    fn stops_here(&self, cx: &App) -> Vec<Stop> {
        self.items_here(cx)
            .iter()
            .flat_map(|i| self.item_stops(i, cx))
            .collect()
    }

    fn heads(&self, cx: &App) -> Vec<Head> {
        let diff = self.shown_diff(cx);
        let diff = diff.as_ref().map(|d| d.read(cx));
        let rows = diff.map_or_else(|| vec![0], |d| d.rows_with_blocks().collect());
        rows.into_iter()
            .flat_map(|row| {
                self.items_at(diff, row)
                    .iter()
                    .scan(0, |ord, item| {
                        let stops = self.item_stops(item, cx);
                        let at = *ord;
                        *ord += stops.len();
                        Some(
                            stops
                                .into_iter()
                                .next()
                                .map(|stop| Head { row, ord: at, stop }),
                        )
                    })
                    .flatten()
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn slot_of(&self, stop: &Stop, cx: &App) -> Option<(Side, u32)> {
        self.placed
            .slots
            .iter()
            .find(|(_, items)| items.iter().any(|i| self.item_stops(i, cx).contains(stop)))
            .map(|(key, _)| *key)
    }

    fn put_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.keys.at = None;
        if let Some(diff) = self.shown_diff(cx) {
            diff.update(cx, |d, cx| {
                d.set_cursor(row, cx);
                d.reveal();
            });
        }
        cx.notify();
    }

    fn land(&mut self, stop: Stop, cx: &mut Context<Self>) {
        self.settle_on(stop, cx);
        if let Some(diff) = self.shown_diff(cx) {
            let diff = diff.read(cx);
            if !diff.cursor_in_view() {
                diff.reveal();
            }
        }
        self.keys.chase.set(true);
        cx.notify();
    }

    fn settle_on(&mut self, stop: Stop, cx: &mut Context<Self>) {
        let slot = self.slot_of(&stop, cx);
        if let Some((diff, (side, line))) = self.shown_diff(cx).zip(slot) {
            diff.update(cx, |d, cx| d.set_cursor_at(side, line, cx));
        }
        let ord = self.stops_here(cx).iter().position(|s| *s == stop);
        self.keys.at = ord.map(|ord| (stop, ord));
    }

    pub(super) fn point_at(&mut self, stop: Stop, cx: &mut Context<Self>) {
        self.keys.area = Area::Diff;
        self.settle_on(stop, cx);
        cx.notify();
    }

    pub(super) fn point_at_draft(&mut self, compose: &Compose, cx: &mut Context<Self>) {
        self.keys.area = Area::Diff;
        self.land(Stop::of(compose), cx);
    }

    pub(super) fn point_at_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keys.area = Area::Diff;
        self.keys.at = None;
        self.keys.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn settle(&mut self, cx: &mut Context<Self>) {
        let diff = self.shown_diff(cx);
        if diff.is_none() && !self.no_diff(cx) {
            return;
        }
        if let Some(diff) = &diff {
            let entered = self.keys.area == Area::Diff;
            diff.update(cx, |d, cx| {
                if d.cursor_row().is_none() && d.row_count() > 0 {
                    d.set_cursor(d.change(None, true).unwrap_or(0), cx);
                    if entered {
                        d.reveal();
                    }
                }
            });
        }
        if let Some(arriving) = self.keys.arriving.take() {
            self.keys.area = Area::Diff;
            match arriving {
                Arrive::Change(forward) => {
                    let row = diff.and_then(|d| d.read(cx).change(None, forward));
                    self.put_row(row.unwrap_or(0), cx);
                }
                Arrive::Comment(forward) => {
                    let mut heads = self.heads(cx);
                    let ix = if forward { 0 } else { heads.len().max(1) - 1 };
                    if ix < heads.len() {
                        self.land(heads.swap_remove(ix).stop, cx);
                    }
                }
            }
            return;
        }
        let Some((stop, ord)) = self.keys.at.take() else {
            return;
        };
        self.settle_on(stop.clone(), cx);
        if self.keys.at.is_none() {
            let ord = match stop {
                Stop::Draft(_) => ord.checked_sub(1),
                _ => Some(ord),
            };
            let stops = self.stops_here(cx);
            self.keys.at = ord
                .zip(stops.len().checked_sub(1))
                .map(|(ord, last)| ord.min(last))
                .map(|ord| (stops[ord].clone(), ord));
        }
    }

    fn step_line(&mut self, forward: bool, cx: &mut Context<Self>) {
        let stops = self.stops_here(cx);
        let ord = self.keys.at.as_ref().map(|(_, ord)| *ord);
        let next = match (ord, forward) {
            (None, true) => Some(0),
            (Some(ix), true) => Some(ix + 1),
            (Some(ix), false) => ix.checked_sub(1),
            (None, false) => None,
        };
        if let Some(stop) = next.and_then(|ix| stops.get(ix)) {
            return self.land(stop.clone(), cx);
        }
        let Some(diff) = self.shown_diff(cx) else {
            return;
        };
        let (row, count) = (
            diff.read(cx).cursor_row().unwrap_or(0),
            diff.read(cx).row_count(),
        );
        match (forward, ord) {
            (false, Some(_)) => self.put_row(row, cx),
            (true, _) if row + 1 < count => self.put_row(row + 1, cx),
            (false, None) if row > 0 => {
                self.put_row(row - 1, cx);
                if let Some(stop) = self.stops_here(cx).pop() {
                    self.land(stop, cx);
                }
            }
            _ => {}
        }
    }

    fn enter_diff(&mut self, cx: &mut Context<Self>) {
        if self.keys.area == Area::Diff {
            return;
        }
        self.keys.area = Area::Diff;
        if self.keys.coasting() {
            self.keys.coast = None;
            self.follow(cx);
        }
        match (&self.keys.at, self.shown_diff(cx)) {
            (Some(_), _) => self.keys.chase.set(true),
            (None, Some(diff)) => diff.read(cx).reveal(),
            (None, None) => {
                if let Some(stop) = self.stops_here(cx).into_iter().next() {
                    self.land(stop, cx);
                }
            }
        }
        cx.notify();
    }

    fn cross(&mut self, side: Side, cx: &mut Context<Self>) -> bool {
        let crossed = self
            .shown_diff(cx)
            .is_some_and(|d| d.update(cx, |d, cx| d.cross(side, cx)));
        if crossed {
            self.keys.at = None;
            if let Some(diff) = self.shown_diff(cx) {
                diff.read(cx).reveal();
            }
            cx.notify();
        }
        crossed
    }

    fn arrow(&mut self, forward: bool, cx: &mut Context<Self>) {
        match (self.showing, self.keys.area) {
            (Showing::Plan, _) => self.move_chip(|at, n| moved(at, forward, 1, n), cx),
            (Showing::Files, Area::Files) => {
                self.move_file(|at, n| at.map_or(0, |at| moved(at, forward, 1, n)), cx)
            }
            (Showing::Files, Area::Diff) => self.step_line(forward, cx),
        }
    }

    fn enter_side(&mut self, cx: &mut Context<Self>) {
        match (self.showing, self.keys.area) {
            (Showing::Plan, _) => self.arrow(true, cx),
            (Showing::Files, Area::Files) if self.on_files(cx) => self.enter_diff(cx),
            (Showing::Files, _) => {
                self.cross(Side::Modified, cx);
            }
        }
    }

    fn leave_side(&mut self, cx: &mut Context<Self>) {
        match (self.showing, self.keys.area) {
            (Showing::Plan, _) => self.arrow(false, cx),
            (Showing::Files, Area::Diff) if !self.cross(Side::Original, cx) => {
                self.keys.area = Area::Files;
                self.keys.show_file.set(true);
                cx.notify();
            }
            _ => {}
        }
    }

    fn page(&mut self, forward: bool, cx: &mut Context<Self>) {
        match (self.showing, self.keys.area, self.shown_diff(cx)) {
            (Showing::Plan, _, _) => scroll_page(&self.keys.plan_scroll, forward),
            (Showing::Files, Area::Files, _) => {
                let row = self
                    .tree_row(cx)
                    .and_then(|ix| self.tree_list.bounds_for_item(ix))
                    .map_or(ROW, |b| b.size.height);
                let rows = self.tree_list.viewport_bounds().size.height / row;
                let by = (rows as usize).saturating_sub(2).max(1);
                self.move_file(|at, n| at.map_or(0, |at| moved(at, forward, by, n)), cx);
            }
            (Showing::Files, Area::Diff, Some(diff)) => {
                self.keys.at = None;
                diff.update(cx, |d, cx| d.page(forward, cx));
            }
            (Showing::Files, Area::Diff, None) => scroll_page(&self.keys.above_scroll, forward),
        }
        cx.notify();
    }

    fn edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let end = |n: usize| if last { n.saturating_sub(1) } else { 0 };
        match (self.showing, self.keys.area, self.shown_diff(cx)) {
            (Showing::Plan, _, _) => self.move_chip(|_, n| end(n), cx),
            (Showing::Files, Area::Files, _) => self.move_file(|_, n| end(n), cx),
            (Showing::Files, Area::Diff, Some(diff)) => {
                let row = end(diff.read(cx).row_count());
                self.put_row(row, cx);
            }
            (Showing::Files, Area::Diff, None) => {
                let mut stops = self.stops_here(cx);
                if !stops.is_empty() {
                    let ix = end(stops.len());
                    self.land(stops.swap_remove(ix), cx);
                }
            }
        }
    }

    fn carry(
        &mut self,
        forward: bool,
        arriving: Arrive,
        wanted: impl Fn(&ReviewFile) -> bool,
        cx: &mut Context<Self>,
    ) {
        let (files, at) = self.walk(cx);
        let path = match (at, forward) {
            (Some(ix), true) => files[ix + 1..].iter().find(|f| wanted(f)),
            (Some(ix), false) => files[..ix].iter().rev().find(|f| wanted(f)),
            (None, true) => files.iter().find(|f| wanted(f)),
            (None, false) => files.iter().rev().find(|f| wanted(f)),
        }
        .map(|f| f.path.clone());
        if let Some(path) = path {
            self.arrive_at(&path, Some(arriving), cx);
        }
    }

    fn next_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.on_files(cx) {
            return;
        }
        let diff = self.shown_diff(cx);
        let from = diff
            .as_ref()
            .filter(|_| self.keys.area == Area::Diff)
            .and_then(|d| d.read(cx).cursor_row());
        let from = match (from, forward, &self.keys.at) {
            (Some(row), false, Some(_)) => Some(row + 1),
            (from, _, _) => from,
        };
        match diff.and_then(|d| d.read(cx).change(from, forward)) {
            Some(row) => {
                self.enter_diff(cx);
                self.put_row(row, cx);
            }
            None => self.carry(
                forward,
                Arrive::Change(forward),
                |f| !f.binary && f.additions + f.deletions > 0,
                cx,
            ),
        }
    }

    fn next_comment(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.on_files(cx) {
            return;
        }
        let row = self
            .shown_diff(cx)
            .and_then(|d| d.read(cx).cursor_row())
            .unwrap_or(0);
        let here = (self.keys.area == Area::Diff).then(|| {
            let ord = self.keys.at.as_ref().map_or(0, |(_, ord)| ord + 1);
            (row, ord)
        });
        let mut heads = self.heads(cx);
        let at = |h: &Head| (h.row, h.ord + 1);
        let next = match (here, forward) {
            (Some(here), true) => heads.iter().position(|h| at(h) > here),
            (Some(here), false) => heads.iter().rposition(|h| at(h) < here),
            (None, true) => (!heads.is_empty()).then_some(0),
            (None, false) => heads.len().checked_sub(1),
        };
        if let Some(ix) = next {
            self.keys.area = Area::Diff;
            return self.land(heads.swap_remove(ix).stop, cx);
        }
        let Some(review) = self.data(cx) else {
            return;
        };
        let talked: std::collections::HashSet<String> = review
            .comments
            .iter()
            .map(|c| c.path.clone())
            .chain(review.notes.iter().map(|n| n.path.clone()))
            .chain(self.composers.keys().filter_map(|c| match c {
                Compose::Line { path, .. } => Some(path.clone()),
                _ => None,
            }))
            .collect();
        self.carry(
            forward,
            Arrive::Comment(forward),
            |f| talked.contains(&f.path),
            cx,
        );
    }

    fn aim<T: PartialEq>(
        &mut self,
        want: impl Fn(&Self, &Stop, &App) -> Option<T>,
        cx: &mut Context<Self>,
    ) -> Option<T> {
        if let Some((stop, _)) = &self.keys.at {
            let found = want(self, stop, cx);
            if found.is_some() {
                self.enter_diff(cx);
            }
            return found;
        }
        let mut found: Vec<(Stop, T)> = Vec::new();
        for stop in self.stops_here(cx) {
            if let Some(t) = want(self, &stop, cx)
                && !found.iter().any(|(_, f)| *f == t)
            {
                found.push((stop, t));
            }
        }
        if found.is_empty() {
            return None;
        }
        let several = found.len() > 1;
        let (stop, target) = found.swap_remove(0);
        self.keys.area = Area::Diff;
        self.land(stop, cx);
        (!several).then_some(target)
    }

    fn root_of(&self, comment: &str, cx: &App) -> Option<String> {
        self.threads(self.data(cx)?, cx)
            .into_iter()
            .find(|t| t.root.id == comment || t.replies.iter().any(|r| r.id == comment))
            .map(|t| t.root.id.clone())
    }

    fn answer_to(&self, note: &str) -> Option<String> {
        self.placed
            .above
            .iter()
            .chain(self.placed.slots.values().flatten())
            .find_map(|i| match i {
                Item::Note { id, replies, .. } if id == note => replies.first().cloned(),
                _ => None,
            })
    }

    fn conversation(&self, stop: &Stop, cx: &App) -> Option<Conversation> {
        match stop {
            Stop::Note(id) => Some(Conversation::Note(id.clone())),
            Stop::Comment(id) => self.root_of(id, cx).map(Conversation::Thread),
            Stop::Draft(Compose::Reply(root)) => Some(Conversation::Thread(root.clone())),
            Stop::Draft(Compose::Note(note)) => Some(Conversation::Note(note.clone())),
            Stop::Draft(_) => None,
        }
    }

    fn open_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.keys.focus.is_focused(window) {
            return cx.propagate();
        }
        if self.showing == Showing::Plan {
            if let Some((_, path)) = self.chip_here(cx) {
                self.keys.area = Area::Files;
                self.select_from_plan(&path, cx);
            }
            return;
        }
        if self.keys.area == Area::Files {
            if self.on_files(cx) {
                self.enter_diff(cx);
            }
            return;
        }
        let Some((stop, _)) = self.keys.at.clone() else {
            let spot = self.shown_diff(cx).and_then(|d| d.read(cx).spot());
            if let (Some(diff), Some(Spot::Collapsed(id))) = (self.shown_diff(cx), spot) {
                diff.update(cx, |d, cx| d.expand(id, cx));
            }
            return;
        };
        match &stop {
            Stop::Draft(compose) => self.focus_draft(compose, window, cx),
            Stop::Comment(id) if self.composers.contains_key(&Compose::Edit(id.clone())) => {
                self.focus_draft(&Compose::Edit(id.clone()), window, cx)
            }
            _ => {
                let target = match self.conversation(&stop, cx) {
                    Some(Conversation::Thread(root)) => self
                        .comment(&root, cx)
                        .filter(|c| c.resolved || c.current_line.is_none())
                        .map(|c| (c.id.clone(), Stop::Comment(c.id.clone()))),
                    Some(Conversation::Note(id)) => self
                        .data(cx)
                        .and_then(|r| r.notes.iter().find(|n| n.id == id))
                        .filter(|n| n.resolved || n.current_line.is_none())
                        .map(|n| (n.id.clone(), Stop::Note(n.id.clone()))),
                    None => None,
                };
                if let Some((id, stop)) = target {
                    self.toggle_shown(&id, cx);
                    self.land(stop, cx);
                }
            }
        }
    }

    pub(super) fn focus_draft(
        &mut self,
        compose: &Compose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(c) = self.composers.get(compose) {
            c.input.update(cx, |s, cx| s.focus(window, cx));
            self.point_at_draft(compose, cx);
        }
    }

    fn comment_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(diff) = self.shown_diff(cx).filter(|_| self.on_files(cx)) else {
            return;
        };
        let host = match &self.keys.at {
            Some((stop, _)) => self.slot_of(stop, cx),
            None => match diff.read(cx).spot() {
                Some(Spot::Line(side, line)) => Some((side, line)),
                _ => None,
            },
        };
        if let Some((side, line)) = host.filter(|(s, l)| diff.read(cx).takes_comment(*s, *l)) {
            self.enter_diff(cx);
            self.compose_line(side, line, window, cx);
        }
    }

    fn reply_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.on_files(cx) {
            return;
        }
        let want = |t: &Self, stop: &Stop, cx: &App| t.conversation(stop, cx);
        match self.aim(want, cx) {
            Some(Conversation::Thread(root)) => {
                self.shown.insert(root.clone());
                self.compose_reply(&root, window, cx);
            }
            Some(Conversation::Note(note)) => match self.answer_to(&note) {
                Some(root) => {
                    self.shown.insert(note);
                    self.shown.insert(root.clone());
                    self.compose_reply(&root, window, cx);
                }
                None => self.compose_note_reply(&note, window, cx),
            },
            None => {}
        }
    }

    fn own_comment(&self, stop: &Stop, cx: &App) -> Option<String> {
        match stop {
            Stop::Comment(id) => self
                .comment(id, cx)
                .filter(|c| editable(c))
                .map(|c| c.id.clone()),
            _ => None,
        }
    }

    fn edit_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.on_files(cx) {
            return;
        }
        if let Some((Stop::Draft(compose), _)) = self.keys.at.clone() {
            return self.focus_draft(&compose, window, cx);
        }
        if let Some(id) = self.aim(Self::own_comment, cx) {
            if let Some(root) = self.root_of(&id, cx) {
                self.shown.insert(root);
            }
            self.compose_edit(&id, window, cx);
        }
    }

    fn delete_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.on_files(cx) {
            return;
        }
        let want = |t: &Self, stop: &Stop, cx: &App| match stop {
            Stop::Draft(compose) => t.composers.contains_key(compose).then(|| stop.clone()),
            _ => t.own_comment(stop, cx).map(Stop::Comment),
        };
        match self.aim(want, cx) {
            Some(Stop::Draft(compose)) => self.discard(&compose, window, cx),
            Some(Stop::Comment(id)) => {
                let edit = Compose::Edit(id.clone());
                match self.composers.contains_key(&edit) {
                    true => self.discard(&edit, window, cx),
                    false => slots::confirm_delete(&cx.weak_entity(), &id, window, cx),
                }
            }
            _ => {}
        }
    }

    fn resolve_here(&mut self, cx: &mut Context<Self>) {
        if !self.on_files(cx) {
            return;
        }
        let want = |t: &Self, stop: &Stop, cx: &App| t.conversation(stop, cx);
        match self.aim(want, cx) {
            Some(Conversation::Thread(root)) => {
                let resolved = self.comment(&root, cx).is_some_and(|c| c.resolved);
                self.settle_on(Stop::Comment(root.clone()), cx);
                self.resolve(&root, !resolved, cx);
            }
            Some(Conversation::Note(note)) => {
                let resolved = self
                    .data(cx)
                    .is_some_and(|r| r.notes.iter().any(|n| n.id == note && n.resolved));
                self.settle_on(Stop::Note(note.clone()), cx);
                self.resolve_note(&note, !resolved, cx);
            }
            None => {}
        }
    }

    fn send_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let writing = self
            .composers
            .iter()
            .find(|(_, c)| c.input.read(cx).focus_handle(cx).is_focused(window))
            .map(|(compose, c)| (compose.clone(), c.input.read(cx).is_composing()));
        let drafted = match &self.keys.at {
            Some((Stop::Draft(c), _)) => Some(c.clone()),
            Some((Stop::Comment(id), _)) => Some(Compose::Edit(id.clone())),
            _ => None,
        }
        .filter(|c| self.composers.contains_key(c) && self.keys.focus.is_focused(window));
        match (writing, self.submit.is_some(), drafted) {
            (Some((_, true)), _, _) => cx.propagate(),
            (Some((compose, false)), _, _) => self.send_composer(&compose, cx),
            (None, true, _) => self.send_submit(cx),
            (None, false, Some(compose)) => self.send_composer(&compose, cx),
            (None, false, None) => cx.propagate(),
        }
    }

    fn resend_undelivered(&mut self, cx: &mut Context<Self>) {
        let undelivered = self.data(cx).is_some_and(model::undelivered);
        if undelivered && !deliver::delivering(&self.ws, cx) {
            self.resend(cx);
        }
    }

    fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.showing = Showing::Files;
        self.keys.area = Area::Files;
        self.filter.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    pub(super) fn leave_filter(&mut self, pick: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.keys.area = Area::Files;
        self.keys.focus.focus(window, cx);
        let (files, at) = self.walk(cx);
        let first = files.first().filter(|_| pick && at.is_none());
        match first.map(|f| f.path.clone()) {
            Some(path) => self.go(&path, cx),
            None => self.keys.show_file.set(true),
        }
        cx.notify();
    }

    fn toggle_layout(&mut self, cx: &mut Context<Self>) {
        if !self.on_files(cx) || self.one_sided() {
            return;
        }
        let mode = match self.mode {
            DiffMode::Unified => DiffMode::Split,
            DiffMode::Split => DiffMode::Unified,
        };
        self.choose_mode(mode, cx);
        match (&self.keys.at, self.shown_diff(cx)) {
            (Some(_), _) => self.keys.chase.set(true),
            (None, Some(diff)) if self.keys.area == Area::Diff => diff.read(cx).reveal(),
            _ => {}
        }
    }

    fn toggle_group_by(&mut self, cx: &mut Context<Self>) {
        let by = match self.layout(cx).1.filter(|_| self.on_files(cx)) {
            Some(GroupBy::Task) => GroupBy::Folder,
            Some(GroupBy::Folder) => GroupBy::Task,
            None => return,
        };
        self.choose_group_by(by, cx);
        self.keys.show_file.set(true);
    }

    fn toggle_plan(&mut self, cx: &mut Context<Self>) {
        match self.showing {
            Showing::Plan => self.show(Showing::Files, cx),
            Showing::Files if self.plan_read(cx).is_some() => {
                self.show(Showing::Plan, cx);
                self.keys.chase.set(true);
            }
            Showing::Files => {}
        }
    }

    pub(super) fn chip_here(&self, cx: &App) -> Option<(String, String)> {
        self.chips(cx).into_iter().nth(self.keys.chip)
    }

    fn chips(&self, cx: &App) -> Vec<(String, String)> {
        self.plan_read(cx)
            .and_then(|p| self.coverage(&p, cx))
            .iter()
            .flatten()
            .flat_map(|phase| {
                phase
                    .files
                    .iter()
                    .chain(phase.tasks.iter().map(|t| &t.files))
            })
            .flat_map(|f| f.chips.iter().map(|c| (f.group.clone(), c.path.clone())))
            .collect()
    }

    fn move_chip(&mut self, to: impl Fn(usize, usize) -> usize, cx: &mut Context<Self>) {
        let count = self.chips(cx).len();
        self.keys.chip = to(self.keys.chip.min(count.saturating_sub(1)), count);
        self.keys.chase.set(true);
        cx.notify();
    }

    fn open_in_editor(&mut self, cx: &mut Context<Self>) {
        let effect = self
            .current(cx)
            .filter(|_| self.on_files(cx))
            .and_then(|(_, file)| self.open_effect(file, cx));
        if let Some(effect) = effect {
            effects::run(effect, cx);
        }
    }

    fn open_plan_doc(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.plan_doc.as_ref().map(|(path, _, _)| path.clone()) else {
            return;
        };
        let from = self.workstream(cx).map(|w| w.item.project_path.clone());
        let _ = (self.services.nav).update(cx, |n, cx| n.show_doc(path, from, window, cx));
    }

    fn close_review(&mut self, cx: &mut Context<Self>) {
        let _ = self.services.nav.update(cx, super::close);
    }

    pub(super) fn esc_taken(&self, cx: &mut App) {
        let _ = self.services.nav.update(cx, |n, cx| n.esc_taken(cx));
    }

    fn step_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (held, layered) = self
            .services
            .nav
            .update(cx, |n, cx| (n.esc_held(cx), n.layered(cx)))
            .unwrap_or_default();
        if held {
            return;
        }
        if layered {
            return cx.propagate();
        }
        self.esc_taken(cx);
        self.keys.focus.focus(window, cx);
        if self.submit.is_some() {
            return self.close_submit(window, cx);
        }
        match (self.showing, self.keys.area) {
            (Showing::Plan, _) => self.show(Showing::Files, cx),
            (Showing::Files, Area::Diff) => {
                self.keys.area = Area::Files;
                self.keys.show_file.set(true);
                cx.notify();
            }
            (Showing::Files, Area::Files) if !self.needle(cx).is_empty() => {
                self.filter.update(cx, |s, cx| s.set_value("", window, cx));
                self.keys.show_file.set(true);
                cx.notify();
            }
            (Showing::Files, Area::Files) => self.close_review(cx),
        }
    }

    fn tree_row(&self, cx: &App) -> Option<usize> {
        let key = format!("file:{}", self.current(cx)?.1.path);
        self.tree_keys.borrow().iter().position(|k| *k == key)
    }

    pub(super) fn reveal_file(&self, cx: &App) {
        if self.keys.show_file.take()
            && let Some(row) = self.tree_row(cx)
        {
            cursor::reveal(&self.tree_list, row, 1);
        }
    }

    pub(super) fn dump_keys(&self, cx: &App) -> Value {
        json!({
            "area": match self.keys.area { Area::Files => "files", Area::Diff => "diff" },
            "at": self.keys.at.as_ref().map(|(stop, _)| stop.tag()),
            "filter": self.filter.read(cx).value().to_string(),
            "chip": (self.showing == Showing::Plan).then(|| self.chip_here(cx).map(|(_, p)| p)),
            "keptSummary": self.kept.as_ref().map(|s| s.summary(cx)),
        })
    }
}
