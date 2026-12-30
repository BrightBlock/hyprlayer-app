use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    App, Bounds, Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point,
    ScrollEvent, ScrollHandle, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
    div,
};
use gpui_component::scroll::ScrollbarHandle;
use hyprlayer_client::session::transcript::ItemKind;
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::super::place::Place;
use super::super::rows::{self, Body};
use super::Transcript;

/// `RESTICK_PX`: scrolling back within this of the bottom follows the tail again.
const RESTICK: f32 = 24.0;
/// Share of the visible transcript height scrolled per Page Up / Page Down, keeping overlap.
const PAGE_SCROLL_FRACTION: f32 = 0.88;
/// Rows past `TAIL_ITEMS` a followed window takes on before it re-tails.
const FOLLOW_SLACK: usize = 30;

// WHY: a scrollbar moves the offset with no event, so its moves are marked here.
#[derive(Clone)]
pub(super) struct Bar {
    scroll: ScrollHandle,
    moved: Rc<Cell<bool>>,
}

impl Bar {
    pub(super) fn new(scroll: &ScrollHandle) -> Self {
        Self {
            scroll: scroll.clone(),
            moved: Rc::default(),
        }
    }
}

impl ScrollbarHandle for Bar {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.scroll.bounds()
    }

    fn offset(&self) -> Point<Pixels> {
        self.scroll.offset()
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.moved.set(true);
        self.scroll.set_offset(offset);
    }

    fn content_size(&self) -> gpui::Size<Pixels> {
        ScrollbarHandle::content_size(&self.scroll)
    }
}

pub(super) enum Follow {
    Page,
    Restuck,
}

impl Transcript {
    /// `scrollToTool`: shows the row holding a tool call, mounting older rows and opening its
    /// group first; the next frame centres it.
    pub fn scroll_to_tool(&mut self, tool: &str, cx: &mut Context<Self>) {
        let item = (self.model.read(cx).entry())
            .and_then(|e| rows::top_level_of(&e.view.items, tool))
            .map(|it| it.id.clone());
        if let Some(item) = item {
            self.scroll_to_item(&item, cx);
        }
    }

    /// `scroll_to_tool` by a top-level item's id, as a permission card has.
    pub fn scroll_to_item(&mut self, item: &str, cx: &mut Context<Self>) {
        let item = item.to_string();
        let shown = {
            let Some(entry) = self.model.read(cx).entry() else {
                return;
            };
            (entry.view.items.iter())
                .filter(|it| rows::is_top_level(it))
                .position(|it| it.id == item)
                .map(|at| at >= self.built.start && at < self.built.end)
        };
        let Some(shown) = shown else {
            return;
        };
        if !shown {
            self.built.first = Some(item.clone());
            self.until = None;
            self.rebuild(cx);
        }
        let Some(row) = (self.built.rows.iter())
            .find(|r| rows::mounted_ids(std::slice::from_ref(r)).contains(&item))
        else {
            return;
        };
        let opened = matches!(row.body, Body::Group { .. }) && self.open.insert(row.id.clone());
        self.jump = Some(row.id.clone());
        self.stuck = false;
        self.away = Some((self.local_rev, self.divider_seq));
        if opened {
            self.sync_store(cx);
        }
        cx.notify();
    }

    fn ends_on(&self, item: &str) -> bool {
        (self.built.rows.last())
            .is_some_and(|r| r.id == item && !matches!(r.body, Body::Group { .. }))
    }

    pub(super) fn landed(&mut self, cx: &mut Context<Self>) {
        let gap = f32::from(self.scroll.max_offset().y + self.scroll.offset().y);
        if gap < RESTICK && !self.built.hidden() {
            self.stuck = true;
            self.away = None;
            self.until = None;
            self.restuck(cx);
        }
        cx.notify();
    }

    pub fn reveal_ask(&mut self, cx: &mut Context<Self>) -> Option<(String, gpui::FocusHandle)> {
        let (item, request) =
            (self.model.read(cx).entry()?.view.items.iter()).find_map(|it| match &it.kind {
                ItemKind::Permission {
                    request_id,
                    decision: None,
                    ..
                } => Some((it.id.clone(), request_id.clone())),
                _ => None,
            })?;
        if !(self.stuck && self.ends_on(&item)) {
            self.scroll_to_item(&item, cx);
        }
        self.asked = Some(request.clone());
        cx.notify();
        Some((request, self.ask_focus.clone()))
    }

    /// Follows the tail again, as a send or Ctrl+End does.
    pub fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.stuck = true;
        self.away = None;
        self.clear_scroll_targets();
        self.last_offset = f32::from(self.scroll.offset().y);
        if self.until.take().is_some() {
            self.built.first = None;
            self.divider_span.set(None);
            self.rebuild(cx);
        } else {
            self.restuck(cx);
        }
        cx.notify();
    }

    /// Jumps to the very top of the transcript, paging in the first window of history if needed.
    pub fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        let changed_window = if self.built.start > 0 {
            let window = self.model.read(cx).entry().and_then(|entry| {
                let top: Vec<&str> = entry
                    .view
                    .items
                    .iter()
                    .filter(|it| rows::is_top_level(it))
                    .map(|it| it.id.as_str())
                    .collect();
                let first = (*top.first()?).to_string();
                let until =
                    (top.len() > rows::TAIL_ITEMS).then(|| top[rows::TAIL_ITEMS - 1].to_string());
                Some((first, until))
            });
            if let Some((first, until)) = window {
                self.built.first = Some(first);
                self.until = until;
                self.divider_span.set(None);
                self.rebuild(cx);
                true
            } else {
                false
            }
        } else {
            false
        };
        let offset = self.scroll.offset();
        self.clear_scroll_targets();
        self.place.take();
        self.scroll.set_offset(gpui::point(offset.x, gpui::px(0.)));
        self.last_offset = 0.;
        if changed_window || self.built.hidden() || f32::from(self.scroll.max_offset().y) > 2. {
            self.stuck = false;
            self.away.get_or_insert((self.local_rev, self.divider_seq));
        }
        if !changed_window {
            self.check_divider_on_scroll(cx);
        }
        cx.notify();
    }

    /// Scrolls up by one viewport (with a line or two of overlap) and unpins follow mode.
    pub fn scroll_page_up(&mut self, cx: &mut Context<Self>) {
        let height = f32::from(self.scroll.bounds().size.height);
        let max = f32::from(self.scroll.max_offset().y);
        let offset = self.scroll.offset();
        let current = f32::from(offset.y);
        let step = (height * PAGE_SCROLL_FRACTION).max(0.);
        let next = (current + step).min(0.);
        if next <= current {
            return;
        }
        self.clear_scroll_targets();
        self.scroll
            .set_offset(gpui::point(offset.x, gpui::px(next)));
        self.last_offset = next;
        if self.stuck && (max + next) > 2. {
            self.stuck = false;
            self.away.get_or_insert((self.local_rev, self.divider_seq));
        }
        self.check_divider_on_scroll(cx);
        cx.notify();
    }

    /// Scrolls down by one viewport (with overlap); reaching the foot pages down or re-pins follow.
    pub fn scroll_page_down(&mut self, cx: &mut Context<Self>) {
        let height = f32::from(self.scroll.bounds().size.height);
        let max = f32::from(self.scroll.max_offset().y);
        let offset = self.scroll.offset();
        let current = f32::from(offset.y);
        let step = (height * PAGE_SCROLL_FRACTION).max(0.);
        let next = (current - step).max(-max);
        let gap = max + next;
        let moved = next < current;
        if moved {
            self.clear_scroll_targets();
            self.scroll
                .set_offset(gpui::point(offset.x, gpui::px(next)));
            self.last_offset = next;
            self.check_divider_on_scroll(cx);
        }
        let mut changed = moved;
        if !self.stuck && gap < RESTICK {
            if self.built.hidden() {
                self.page_down(cx);
                return;
            }
            self.stuck = true;
            self.away = None;
            self.until = None;
            self.restuck(cx);
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn clear_scroll_targets(&mut self) {
        self.anchor = None;
        self.anchor_at.set(None);
        self.anchor_end = None;
        self.anchor_end_at.set(None);
        self.jump = None;
    }

    /// `newTurns`: another device's turns that landed since the user scrolled away.
    pub(super) fn new_turns(&self) -> u64 {
        self.away
            .filter(|(_, divider)| self.divider_seq.is_some() && self.divider_seq != *divider)
            .map_or(0, |(rev, _)| self.local_rev.saturating_sub(rev))
    }

    /// Keeps the window bounded as turns land: following, rows scrolled off the top drop; scrolled
    /// up, the window's end holds at `hold_at`, so nothing the reader sees moves.
    pub(super) fn retail(&mut self, hold_at: Option<String>) -> bool {
        let gap = f32::from(self.scroll.max_offset().y + self.scroll.offset().y);
        let over = self.built.rows.len() > rows::TAIL_ITEMS + FOLLOW_SLACK;
        if self.stuck && gap <= 2. && over {
            self.trim_top();
            true
        } else if !self.stuck && over && self.until.is_none() && hold_at.is_some() {
            self.until = hold_at;
            true
        } else {
            false
        }
    }

    /// Whole rows, so a folded run keeps its id and count.
    fn trim_top(&mut self) {
        let rows = &self.built.rows;
        self.built.first = (rows.len().checked_sub(rows::TAIL_ITEMS))
            .and_then(|at| rows.get(at))
            .map(|r| r.id.clone())
            .or(self.built.first.take());
    }

    /// The reader reached the held end: the next page mounts below, and rows above it drop with
    /// the old last row kept where it was.
    pub(super) fn page_down(&mut self, cx: &mut Context<Self>) {
        let kept = self.built.rows.last().map(|r| r.id.clone());
        self.until = self.built.next_page.clone();
        self.rebuild(cx);
        let rows = &self.built.rows;
        let at = (rows.iter()).position(|r| Some(&r.id) == kept.as_ref());
        // A screen's worth above the kept row stays, whatever the page added below it.
        let from = (rows.len().checked_sub(rows::TAIL_ITEMS))
            .zip(at)
            .map(|(tail, at)| tail.min(at.saturating_sub(rows::TAIL_ITEMS / 2)))
            .filter(|from| *from > 0);
        if let Some(from) = from {
            self.built.first = rows.get(from).map(|r| r.id.clone());
            self.rebuild(cx);
        }
        self.anchor_end = kept;
        cx.notify();
    }

    /// Back at the bottom by scrolling: the window re-tails without waiting for the next delta.
    pub(super) fn restuck(&mut self, cx: &mut Context<Self>) {
        if self.built.rows.len() > rows::TAIL_ITEMS + FOLLOW_SLACK {
            self.trim_top();
            self.rebuild(cx);
        }
    }

    /// `on_scroll`: notifies only when stuck, away, pagination or divider visibility transitions.
    pub(super) fn on_scroll(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = (self.stuck, self.away);
        let follow = self.follow();
        if self.stuck
            && event.delta.pixel_delta(window.line_height()).y > gpui::px(0.)
            && f32::from(self.scroll.max_offset().y + self.scroll.offset().y) > 2.
        {
            self.stuck = false;
            self.away = Some((self.local_rev, self.divider_seq));
            self.last_offset = f32::from(self.scroll.offset().y);
        }
        match follow {
            Some(Follow::Page) => self.page_down(cx),
            Some(Follow::Restuck) => self.restuck(cx),
            None => {}
        }
        let divider_changed = self.check_divider_on_scroll(cx);
        let images_due = self.images.awaiting_view();
        if follow.is_some() || divider_changed || images_due || (self.stuck, self.away) != before {
            cx.notify();
        }
    }

    fn check_divider_on_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        if self.divider.is_none() {
            return false;
        }
        let Some((rel_top, rel_bottom)) = self.divider_span.get() else {
            return false;
        };
        let y = self.scroll.offset().y;
        let view = self.scroll.bounds();
        let bounds = Bounds {
            origin: gpui::point(view.origin.x, rel_top + y),
            size: gpui::size(view.size.width, rel_bottom - rel_top),
        };
        let was_seen = self.divider_seen.get();
        let passed = read_past(Some(&bounds), view, &self.divider_seen);
        if passed {
            self.model.update(cx, |m, cx| m.clear_divider(cx));
            return true;
        }
        self.divider_seen.get() != was_seen
    }

    // WHY: layout moves the offset too, so only the scrollbar's own move lets go here.
    pub(super) fn follow(&mut self) -> Option<Follow> {
        let (offset, max) = (self.scroll.offset().y, self.scroll.max_offset().y);
        let (offset, max, gap) = (f32::from(offset), f32::from(max), f32::from(max + offset));
        let moved = offset - self.last_offset;
        let dragged = self.bar.moved.take();
        let next = if self.stuck && dragged && gap > 2. {
            self.stuck = false;
            self.away = Some((self.local_rev, self.divider_seq));
            None
        } else if !self.stuck && moved < 0. && gap < RESTICK {
            if self.built.hidden() {
                self.last_offset = offset;
                return Some(Follow::Page);
            }
            self.stuck = true;
            self.away = None;
            self.until = None;
            Some(Follow::Restuck)
        } else {
            None
        };
        // While stuck, render pins the scroll handle back to `-max`.
        self.last_offset = if self.stuck { -max } else { offset };
        next
    }

    pub(super) fn show_earlier(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Some(entry) = model.entry() else {
            return;
        };
        let top: Vec<&str> = entry
            .view
            .items
            .iter()
            .filter(|it| rows::is_top_level(it))
            .map(|it| it.id.as_str())
            .collect();
        let start = self.built.start.saturating_sub(rows::EARLIER_ITEMS);
        self.anchor = self.built.rows.first().map(|r| r.id.clone());
        self.built.first = top.get(start).map(|id| id.to_string());
        self.stuck = false;
        self.away = Some((self.local_rev, self.divider_seq));
        self.rebuild(cx);
    }

    /// A Goal view timeline row's jump: the row whose item sent `message` scrolls to the top.
    pub fn jump_to_message(&mut self, message: &str, cx: &mut Context<Self>) {
        let item = self.model.read(cx).entry().and_then(|entry| {
            entry.view.items.iter().find_map(|it| match &it.kind {
                ItemKind::User {
                    client_message_id: Some(c),
                    ..
                } if c == message => Some(it.id.clone()),
                _ => None,
            })
        });
        if let Some(item) = item.filter(|id| self.built.rows.iter().any(|r| &r.id == id)) {
            self.anchor = Some(item);
            // With nothing to scroll, `follow` never sees a move that would stick it again.
            if f32::from(self.scroll.max_offset().y) > 0. {
                self.stuck = false;
            }
            cx.notify();
        }
    }
}

/// `SyncDivider`'s observer: the divider was in `view`, then left it through the top. A pin to the
/// bottom can carry it off before it ever showed; that isn't reading past it.
pub(super) fn read_past(
    divider: Option<&Bounds<Pixels>>,
    view: Bounds<Pixels>,
    seen: &Cell<bool>,
) -> bool {
    let Some(divider) = divider else {
        return false;
    };
    if divider.bottom() > view.top() && divider.top() < view.bottom() {
        seen.set(true);
        return false;
    }
    let passed = seen.get() && divider.bottom() < view.top();
    if passed {
        seen.set(false);
    }
    passed
}

/// The offset lands on the next frame, and `refresh` is a no-op mid-draw.
pub(super) fn redraw(transcript: &WeakEntity<Transcript>, cx: &mut App) {
    let transcript = transcript.clone();
    cx.defer(move |cx| {
        let _ = transcript.update(cx, |_, cx| cx.notify());
    });
}

/// After a new width has reflowed the column, puts the reader's row back; otherwise reads their
/// place. `rows` names the column children that are rows. True if the offset moved.
pub(super) fn hold_place(
    place: &RefCell<Option<Place>>,
    scroll: &ScrollHandle,
    bounds: &[Bounds<Pixels>],
    rows: &[(usize, String)],
) -> bool {
    let view = scroll.bounds();
    let rows = || {
        rows.iter()
            .filter_map(|(at, id)| bounds.get(*at).map(|b| (id.as_str(), *b)))
    };
    let Some(width) = bounds.first().map(|b| b.size.width) else {
        return false;
    };
    let mut place = place.borrow_mut();
    match place.as_mut().and_then(|p| p.reflow(width, view, rows())) {
        Some(by) => {
            let offset = scroll.offset();
            scroll.set_offset(gpui::point(offset.x, offset.y + by));
            by != gpui::px(0.)
        }
        None => {
            *place = Place::read(width, view, rows());
            false
        }
    }
}

/// `scrollIntoView({ block: "center" })`, or the top when the row is taller than the pane.
pub(super) fn center(scroll: &ScrollHandle, row: Option<&Bounds<Pixels>>) {
    let Some(row) = row else {
        return;
    };
    let (view, offset) = (scroll.bounds(), scroll.offset());
    let room = view.size.height - row.size.height;
    let top = view.top()
        + if room > gpui::px(0.) {
            room / 2.
        } else {
            gpui::px(0.)
        };
    let max = f32::from(scroll.max_offset().y);
    let y = f32::from(offset.y + top - row.top()).clamp(-max, 0.);
    scroll.set_offset(gpui::point(offset.x, gpui::px(y)));
}

pub(super) fn turns_label(count: u64) -> String {
    format!("{count} new {}", if count == 1 { "turn" } else { "turns" })
}

/// The pill over the transcript's foot that leads back to the latest.
pub(super) fn latest_pill(label: String, cx: &mut Context<Transcript>) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .absolute()
        .bottom(zpx(12.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(tracked(
            "transcript:latest",
            div()
                .id("transcript:latest")
                .relative()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .rounded_full()
                .border_1()
                .border_color(t.info.opacity(0.4))
                .bg(t.panel)
                .px(zpx(12.))
                .py(zpx(4.))
                .shadow(elevation::pop(cx))
                .typed(Type::Meta)
                .text_color(t.info)
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2))
                .on_click(cx.listener(|this, _, _, cx| this.scroll_to_bottom(cx)))
                .child(icon(Key::ArrowDown, Size::Xs))
                .child(label),
        ))
}
