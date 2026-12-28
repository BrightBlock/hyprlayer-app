use std::collections::HashSet;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Bounds, Context, Div, DragMoveEvent, IntoElement, ParentElement as _, Pixels, Point, Render,
    ScrollHandle, Styled as _, Subscription, Task, WeakEntity, Window, div, point, px,
};
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_ui::scale::{BASE_REM, zpx};
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;

use super::{RAIL_W, SLOT_H, Sidebar, TILE, TILE_RADIUS, TileState, face, needs_badge, ring};
use crate::services::call_on;

pub(super) const RAIL_GAP: f32 = 8.0;
pub(super) const RAIL_TOP_PAD: f32 = 4.0;

const DRAG_DISTANCE: f32 = 5.0;
const SCROLL_EDGE: f32 = 28.0;
const SCROLL_STEP: f32 = 8.0;
const SCROLL_TICK: Duration = Duration::from_millis(16);

#[derive(Clone)]
pub(super) struct DraggedProject {
    pub(super) path: String,
}

pub(super) struct DraggedProjectTile {
    sidebar: WeakEntity<Sidebar>,
    face: face::TileFace,
    name: String,
    path: String,
    needs: usize,
}

impl DraggedProjectTile {
    pub(super) fn new(
        sidebar: WeakEntity<Sidebar>,
        face: face::TileFace,
        name: String,
        path: String,
        needs: usize,
    ) -> Self {
        Self {
            sidebar,
            face,
            name,
            path,
            needs,
        }
    }
}

impl Render for DraggedProjectTile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lifted = self
            .sidebar
            .read_with(cx, |s, _| s.rail_drag_lifted())
            .unwrap_or(false);
        if !lifted {
            return div().into_any_element();
        }
        let t = tokens(cx);
        let body = face::face_body(
            &self.face,
            &self.name,
            face::Look::RAIL,
            "drag-project",
            &self.path,
            t,
        );
        let badge = face::face_badge(&self.face, face::Look::RAIL, "drag-project", &self.path, t);
        let tile = div()
            .relative()
            .size(zpx(TILE))
            .rounded(zpx(TILE_RADIUS))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .bg(t.surface_2)
            .shadow_md()
            .child(body);
        tracked(
            "rail-drag-ghost",
            div()
                .relative()
                .flex_none()
                .size(zpx(TILE))
                .opacity(0.95)
                .child(
                    div()
                        .relative()
                        .size(zpx(TILE))
                        .rounded(zpx(TILE_RADIUS))
                        .shadow(ring(t.ink.opacity(0.22)))
                        .child(tile),
                )
                .children(badge)
                .when(self.needs > 0, |el| el.child(needs_badge(self.needs, t))),
        )
        .into_any_element()
    }
}

pub(super) struct RailDrag {
    pub(super) path: String,
    origin: Point<Pixels>,
    pub(super) lifted: bool,
    pub(super) target_index: usize,
    pub(super) inside: bool,
    pointer: Point<Pixels>,
    auto_scroll: Option<Task<()>>,
    _escape: Subscription,
}

#[derive(Default)]
pub(super) struct ReorderSaves {
    shown: Option<Vec<String>>,
    in_flight: bool,
    queued: Option<Vec<String>>,
    floor: Option<u64>,
}

pub(super) fn apply_order(live: &[ProjectView], order: &[String]) -> Vec<ProjectView> {
    let mut seen = HashSet::with_capacity(live.len());
    let ordered = order.iter().filter_map(|path| {
        let project = live.iter().find(|p| p.path == *path)?;
        seen.insert(project.path.as_str()).then(|| project.clone())
    });
    let mut out: Vec<ProjectView> = ordered.collect();
    out.extend(
        live.iter()
            .filter(|p| !seen.contains(p.path.as_str()))
            .cloned(),
    );
    out
}

fn same_order(live: &[ProjectView], paths: &[String]) -> bool {
    live.len() == paths.len() && live.iter().zip(paths).all(|(p, path)| p.path == *path)
}

fn move_path(paths: &[String], path: &str, to: usize) -> Option<Vec<String>> {
    let from = paths.iter().position(|p| p == path)?;
    let clamped = to.min(paths.len().saturating_sub(1));
    if from == clamped {
        return None;
    }
    let mut next = paths.to_vec();
    let moved = next.remove(from);
    next.insert(clamped, moved);
    Some(next)
}

pub(super) fn preview_order(projects: &[ProjectView], drag: &RailDrag) -> Vec<ProjectView> {
    if !drag.lifted || !drag.inside {
        return projects.to_vec();
    }
    let Some(from) = projects.iter().position(|p| p.path == drag.path) else {
        return projects.to_vec();
    };
    let to = drag.target_index.min(projects.len().saturating_sub(1));
    if from == to {
        return projects.to_vec();
    }
    let mut next = projects.to_vec();
    let moved = next.remove(from);
    next.insert(to, moved);
    next
}

pub(super) fn rail_drop_slot(state: TileState, inside: bool, t: Tokens) -> Div {
    let border = match inside {
        true => t.ink.opacity(0.24),
        false => t.edge,
    };
    let fill = match inside {
        true => t.surface_2.opacity(0.55),
        false => t.surface_2.opacity(0.25),
    };
    let active_pill = (state == TileState::Active).then(|| {
        div()
            .absolute()
            .left_0()
            .top(zpx((SLOT_H - 32.0) / 2.0))
            .w(zpx(4.0))
            .h(zpx(32.0))
            .rounded_r(zpx(4.0))
            .bg(t.ink.opacity(0.35))
    });
    div()
        .relative()
        .flex_none()
        .w(zpx(RAIL_W))
        .h(zpx(SLOT_H))
        .flex()
        .items_center()
        .justify_center()
        .children(active_pill)
        .child(
            div()
                .size(zpx(TILE))
                .rounded(zpx(TILE_RADIUS))
                .border_1()
                .border_dashed()
                .border_color(border)
                .bg(fill),
        )
}

fn zoom_scale(window: &Window) -> f32 {
    f32::from(window.rem_size()) / BASE_REM
}

fn moved_past(origin: Point<Pixels>, pointer: Point<Pixels>, scale: f32) -> bool {
    let dx = f32::from(pointer.x - origin.x);
    let dy = f32::from(pointer.y - origin.y);
    dx.hypot(dy) > DRAG_DISTANCE * scale
}

fn clamped_offset_y(scroll: &ScrollHandle) -> Pixels {
    scroll.offset().y.clamp(-scroll.max_offset().y, px(0.0))
}

fn slot_hit(
    pointer: Point<Pixels>,
    bounds: Bounds<Pixels>,
    offset_y: Pixels,
    count: usize,
    scale: f32,
) -> (bool, usize) {
    let inside = bounds.contains(&pointer);
    if count <= 1 {
        return (inside, 0);
    }
    let pitch = (SLOT_H + RAIL_GAP) * scale;
    let top_pad = RAIL_TOP_PAD * scale;
    let content_y = f32::from(pointer.y - bounds.origin.y - offset_y) - top_pad;
    let index = (content_y / pitch).floor().clamp(0.0, (count - 1) as f32) as usize;
    (inside, index)
}

fn edge_scroll_delta(pointer: Point<Pixels>, bounds: Bounds<Pixels>, scale: f32) -> f32 {
    if !bounds.contains(&pointer) {
        return 0.0;
    }
    let edge = SCROLL_EDGE * scale;
    let top_dist = f32::from(pointer.y - bounds.top());
    let bot_dist = f32::from(bounds.bottom() - pointer.y);
    if top_dist < edge && top_dist <= bot_dist {
        SCROLL_STEP * scale
    } else if bot_dist < edge {
        -SCROLL_STEP * scale
    } else {
        0.0
    }
}

fn can_scroll(offset_y: f32, max_y: f32, delta: f32) -> bool {
    (delta > 0.0 && offset_y < -0.5) || (delta < 0.0 && max_y > 0.5 && offset_y > -max_y + 0.5)
}

impl Sidebar {
    pub(super) fn rail_drag_lifted(&self) -> bool {
        self.rail_drag.as_ref().is_some_and(|drag| drag.lifted)
    }

    pub(super) fn record_rail_press(&mut self, path: String, position: Point<Pixels>) {
        self.rail_press = Some((path, position));
    }

    pub(super) fn clear_rail_press(&mut self) {
        self.rail_press = None;
    }

    pub(super) fn sync_rail_drag_scroll(&mut self, count: usize, window: &Window) {
        let scale = zoom_scale(window);
        let bounds = self.rail_scroll.bounds();
        let offset_y = clamped_offset_y(&self.rail_scroll);
        if let Some(drag) = self.rail_drag.as_mut().filter(|d| d.lifted) {
            let (inside, target_index) = slot_hit(drag.pointer, bounds, offset_y, count, scale);
            drag.inside = inside;
            drag.target_index = target_index;
        }
    }

    pub(super) fn ordered_projects(&self, cx: &gpui::App) -> Vec<ProjectView> {
        let live = self.projects(cx).unwrap_or_default();
        match &self.rail_saves.shown {
            Some(order) => apply_order(live, order),
            None => live.to_vec(),
        }
    }

    pub(super) fn reconcile_pending_order(&mut self, cx: &mut Context<Self>) {
        if self.rail_saves.in_flight || self.rail_saves.queued.is_some() {
            return;
        }
        let Some(floor) = self.rail_saves.floor else {
            return;
        };
        let query = self.services.bootstrap.read(cx);
        if !query.settled() || query.error().is_some() || query.value_read() <= floor {
            return;
        }
        self.rail_saves.shown = None;
        self.rail_saves.floor = None;
    }

    pub(super) fn begin_rail_drag(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pointer = window.mouse_position();
        let origin = self
            .rail_press
            .take()
            .filter(|(p, _)| *p == path)
            .map_or(pointer, |(_, at)| at);
        let scale = zoom_scale(window);
        let lifted = moved_past(origin, pointer, scale);
        if lifted {
            self.hovered_tile = None;
        }
        let bounds = self.rail_scroll.bounds();
        let offset_y = clamped_offset_y(&self.rail_scroll);
        let count = self.ordered_projects(cx).len();
        let (inside, target_index) = slot_hit(pointer, bounds, offset_y, count, scale);
        let sidebar = cx.weak_entity();
        let escape = cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key == "escape"
                && !event.keystroke.modifiers.modified()
                && sidebar
                    .read_with(cx, |s, _| s.rail_drag.is_some())
                    .unwrap_or(false)
            {
                cx.stop_active_drag(window);
                let _ = sidebar.update(cx, |this, cx| this.cancel_rail_drag(cx));
                cx.stop_propagation();
            }
        });
        self.rail_drag = Some(RailDrag {
            path,
            origin,
            lifted,
            target_index,
            inside,
            pointer,
            auto_scroll: None,
            _escape: escape,
        });
        if lifted {
            self.sync_auto_scroll(window, cx);
            cx.notify();
        }
    }

    pub(super) fn move_rail_drag(
        &mut self,
        e: &DragMoveEvent<DraggedProject>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.ordered_projects(cx).len();
        let scale = zoom_scale(window);
        let offset_y = clamped_offset_y(&self.rail_scroll);
        let (inside, target_index) = slot_hit(e.event.position, e.bounds, offset_y, count, scale);
        let (became_lifted, lifted, changed) = match &mut self.rail_drag {
            Some(drag) => {
                let was_lifted = drag.lifted;
                if !drag.lifted && moved_past(drag.origin, e.event.position, scale) {
                    drag.lifted = true;
                }
                let prev = (drag.inside, drag.target_index);
                drag.pointer = e.event.position;
                drag.inside = inside;
                drag.target_index = target_index;
                (
                    !was_lifted && drag.lifted,
                    drag.lifted,
                    drag.lifted && (!was_lifted || prev != (inside, target_index)),
                )
            }
            None => return,
        };
        if became_lifted {
            self.hovered_tile = None;
        }
        if lifted {
            self.sync_auto_scroll(window, cx);
        }
        if changed {
            cx.notify();
        }
    }

    pub(super) fn drop_rail_drag(
        &mut self,
        dragged: &DraggedProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rail_press = None;
        let Some(drag) = self.rail_drag.take() else {
            return;
        };
        let pointer = window.mouse_position();
        let scale = zoom_scale(window);
        let lifted = drag.lifted || moved_past(drag.origin, pointer, scale);
        if !lifted {
            if let Some(nav) = self.nav.upgrade() {
                nav.update(cx, |n, cx| n.open_project(&dragged.path, cx));
            }
            cx.notify();
            return;
        }
        let (inside, target_index) = if pointer == drag.pointer {
            (drag.inside, drag.target_index)
        } else {
            let count = self.ordered_projects(cx).len();
            let bounds = self.rail_scroll.bounds();
            let offset_y = clamped_offset_y(&self.rail_scroll);
            slot_hit(pointer, bounds, offset_y, count, scale)
        };
        if inside {
            self.commit_rail_reorder(&dragged.path, target_index, cx);
        }
        cx.notify();
    }

    pub(super) fn cancel_rail_drag(&mut self, cx: &mut Context<Self>) {
        self.rail_press = None;
        if self.rail_drag.take().is_some() {
            cx.notify();
        }
    }

    fn commit_rail_reorder(&mut self, path: &str, target_index: usize, cx: &mut Context<Self>) {
        let current: Vec<String> = self
            .ordered_projects(cx)
            .into_iter()
            .map(|p| p.path)
            .collect();
        let Some(next) = move_path(&current, path, target_index) else {
            return;
        };
        self.rail_saves.shown = Some(next.clone());
        self.rail_saves.floor = None;
        if self.rail_saves.in_flight {
            self.rail_saves.queued = Some(next);
            return;
        }
        self.send_rail_reorder(next, cx);
    }

    fn send_rail_reorder(&mut self, order: Vec<String>, cx: &mut Context<Self>) {
        self.rail_saves.in_flight = true;
        let request = order.clone();
        call_on(
            &self.services.connection,
            &self.services.io,
            move |c| async move { c.reorder_projects(request).await },
            move |this, result, cx| {
                this.rail_saves.in_flight = false;
                if let Some(queued) = this.rail_saves.queued.take() {
                    this.send_rail_reorder(queued, cx);
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        let query = this.services.bootstrap.read(cx);
                        let matched = query.settled()
                            && query.error().is_none()
                            && this
                                .projects(cx)
                                .is_some_and(|live| same_order(live, &order));
                        if matched {
                            this.rail_saves.shown = None;
                            this.rail_saves.floor = None;
                        } else {
                            this.rail_saves.floor = Some(query.fetches());
                            this.services.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        this.rail_saves.shown = None;
                        this.rail_saves.floor = None;
                        if let Some(nav) = this.nav.upgrade() {
                            nav.update(cx, |n, cx| n.fail(&err, cx));
                        }
                        cx.notify();
                    }
                }
            },
            cx,
        );
    }

    fn sync_auto_scroll(&mut self, window: &Window, cx: &mut Context<Self>) {
        let scale = zoom_scale(window);
        let bounds = self.rail_scroll.bounds();
        let offset = self.rail_scroll.offset();
        let max_offset = self.rail_scroll.max_offset();
        let Some(drag) = &mut self.rail_drag else {
            return;
        };
        if !drag.lifted {
            drag.auto_scroll = None;
            return;
        }
        let delta = edge_scroll_delta(drag.pointer, bounds, scale);
        if delta == 0.0 || !can_scroll(f32::from(offset.y), f32::from(max_offset.y), delta) {
            drag.auto_scroll = None;
            return;
        }
        if drag.auto_scroll.is_some() {
            return;
        }
        drag.auto_scroll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(SCROLL_TICK).await;
                let keep_going = this
                    .update_in(cx, |this, window, cx| {
                        if !cx.has_active_drag() {
                            this.rail_drag = None;
                            cx.notify();
                            return false;
                        }
                        let scale = zoom_scale(window);
                        let bounds = this.rail_scroll.bounds();
                        let offset = this.rail_scroll.offset();
                        let max_offset = this.rail_scroll.max_offset();
                        let count = this.ordered_projects(cx).len();
                        let Some(drag) = &mut this.rail_drag else {
                            return false;
                        };
                        if !drag.lifted {
                            drag.auto_scroll = None;
                            return false;
                        }
                        let delta = edge_scroll_delta(drag.pointer, bounds, scale);
                        if delta == 0.0
                            || !can_scroll(f32::from(offset.y), f32::from(max_offset.y), delta)
                        {
                            drag.auto_scroll = None;
                            return false;
                        }
                        let next_y =
                            (f32::from(offset.y) + delta).clamp(-f32::from(max_offset.y), 0.0);
                        this.rail_scroll.set_offset(point(offset.x, px(next_y)));
                        let (inside, target_index) =
                            slot_hit(drag.pointer, bounds, px(next_y), count, scale);
                        drag.inside = inside;
                        drag.target_index = target_index;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }
}
