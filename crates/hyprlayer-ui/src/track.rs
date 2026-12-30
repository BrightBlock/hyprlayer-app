//! Each tracked element's visible window bounds by id, re-recorded every frame, so the drive
//! bridge and tests can find, click and list what is painted.

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
use std::cell::RefCell;
use std::collections::BTreeMap;
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, AnyView, App, AppContext as _, AvailableSpace, Bounds, Context, ElementId,
    Global, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled, Window, anchored,
    canvas, deferred, div, point, px,
};
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
use gpui::{EntityId, Hitbox, HitboxBehavior};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::tooltip::Tooltip;

use crate::icon::{Key, Size as IconSize, icon};
use crate::popover::{FLOAT_LAYER, panel};
use crate::scale::zpx;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed};

/// Whether drive-bridge tracking is compiled into this build.
pub const ENABLED: bool = cfg!(any(debug_assertions, feature = "drive-bridge"));

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorRect {
    pub visible: Bounds<Pixels>,
    pub clip: Bounds<Pixels>,
}

/// Runtime bounds for the few production targets a tour step can point at. Inactive frames attach
/// no canvases and leave the map empty.
#[derive(Default)]
pub struct Anchors {
    active: bool,
    bounds: BTreeMap<SharedString, AnchorRect>,
}

impl Global for Anchors {}

impl Anchors {
    /// Called by the root view at the top of its render: clears the map and toggles recording.
    pub fn begin(cx: &mut App, active: bool) {
        if active {
            let anchors = cx.default_global::<Self>();
            anchors.active = true;
            anchors.bounds.clear();
        } else if cx.has_global::<Self>() {
            let anchors = cx.global_mut::<Self>();
            anchors.active = false;
            anchors.bounds.clear();
        }
    }

    pub fn active(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|a| a.active)
    }

    pub fn find(cx: &App, id: &str) -> Option<Bounds<Pixels>> {
        cx.try_global::<Self>()?.bounds.get(id).map(|r| r.visible)
    }

    pub fn find_rect(cx: &App, id: &str) -> Option<AnchorRect> {
        cx.try_global::<Self>()?.bounds.get(id).copied()
    }
}

/// Records `el`'s visible bounds in `Anchors` while `Anchors::active(cx)` is true; otherwise
/// returns `el` unchanged. `el` must be positioned (`relative` or `absolute`).
pub fn anchor<E: ParentElement + Styled>(id: impl Into<SharedString>, el: E, cx: &App) -> E {
    if !Anchors::active(cx) {
        return el;
    }
    let id = id.into();
    el.child(
        canvas(
            move |bounds, window, cx| {
                let clip = window.content_mask().bounds;
                let visible = bounds.intersect(&clip);
                if !visible.is_empty() {
                    cx.default_global::<Anchors>()
                        .bounds
                        .insert(id, AnchorRect { visible, clip });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintedSlant {
    pub bounds: Bounds<Pixels>,
    pub slant: f32,
    pub fill: Hsla,
    pub text: Hsla,
    pub focused: bool,
    pub ring: Option<Hsla>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintedFocusRing {
    pub bounds: Bounds<Pixels>,
    pub color: Hsla,
}

/// Bounds by id, and the ids in the order this frame recorded them.
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
#[derive(Default)]
pub struct Tracker {
    bounds: BTreeMap<SharedString, Recorded>,
    order: Vec<Recorded>,
    last: Vec<Recorded>,
    spinners: u32,
    slants: Vec<PaintedSlant>,
    focus_rings: Vec<PaintedFocusRing>,
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
#[derive(Clone)]
struct Recorded {
    id: SharedString,
    view: EntityId,
    bounds: Bounds<Pixels>,
    hitbox: Option<Hitbox>,
}

pub enum Aim {
    Open(Point<Pixels>),
    Covered {
        at: Point<Pixels>,
        by: Vec<SharedString>,
    },
}

impl Aim {
    pub fn at(&self) -> Point<Pixels> {
        match self {
            Self::Open(at) | Self::Covered { at, .. } => *at,
        }
    }
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
impl Global for Tracker {}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
impl Tracker {
    /// Called by the root view at the top of its render, before this frame's elements record.
    pub fn clear(cx: &mut App) {
        let t = cx.default_global::<Self>();
        t.bounds.clear();
        t.last = std::mem::take(&mut t.order);
        t.spinners = 0;
        t.slants.clear();
        t.focus_rings.clear();
    }

    pub fn slanted_at(cx: &App, at: Point<Pixels>) -> Option<PaintedSlant> {
        cx.try_global::<Self>()?
            .slants
            .iter()
            .rev()
            .find(|s| s.bounds.contains(&at))
            .copied()
    }

    pub fn focus_ring_at(cx: &App, at: Point<Pixels>) -> Option<PaintedFocusRing> {
        cx.try_global::<Self>()?
            .focus_rings
            .iter()
            .rev()
            .find(|r| r.bounds.contains(&at))
            .copied()
    }

    pub fn spinners(cx: &App) -> u32 {
        cx.try_global::<Self>().map_or(0, |t| t.spinners)
    }

    pub fn find(cx: &App, id: &str) -> Option<Bounds<Pixels>> {
        cx.try_global::<Self>()?.bounds.get(id).map(|r| r.bounds)
    }

    pub fn aim(cx: &App, window: &Window, id: &str) -> Option<Aim> {
        let t = cx.try_global::<Self>()?;
        let target = t.bounds.get(id)?;
        let at = target.bounds.center();
        let hit = |r: &Recorded| {
            r.hitbox
                .as_ref()
                .is_some_and(|h| h.is_hovered_at(at, window))
        };
        // WHY: a `record`ed id has no hitbox to test, so it reads as open.
        Some(match target.hitbox.is_none() || hit(target) {
            true => Aim::Open(at),
            false => Aim::Covered {
                at,
                by: t
                    .order
                    .iter()
                    .rev()
                    .filter(|r| r.id != id && hit(r))
                    .map(|r| r.id.clone())
                    .collect(),
            },
        })
    }

    fn push(&mut self, recorded: Recorded) {
        self.bounds.insert(recorded.id.clone(), recorded.clone());
        self.order.push(recorded);
    }

    pub fn ids(cx: &App) -> Vec<(SharedString, Bounds<Pixels>)> {
        cx.try_global::<Self>()
            .map(|t| {
                t.bounds
                    .iter()
                    .map(|(k, v)| (k.clone(), v.bounds))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Zero-cost placeholder when tracking is compiled out of release builds.
#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
#[derive(Default)]
pub struct Tracker(());

#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
impl Tracker {
    #[inline(always)]
    pub fn clear(_: &mut App) {}

    #[inline(always)]
    pub fn find(_: &App, _: &str) -> Option<Bounds<Pixels>> {
        None
    }

    #[inline(always)]
    pub fn ids(_: &App) -> Vec<(SharedString, Bounds<Pixels>)> {
        Vec::new()
    }

    #[inline(always)]
    pub fn aim(_: &App, _: &Window, _: &str) -> Option<Aim> {
        None
    }

    #[inline(always)]
    pub fn spinners(_: &App) -> u32 {
        0
    }

    #[inline(always)]
    pub fn slanted_at(_: &App, _: Point<Pixels>) -> Option<PaintedSlant> {
        None
    }

    #[inline(always)]
    pub fn focus_ring_at(_: &App, _: Point<Pixels>) -> Option<PaintedFocusRing> {
        None
    }
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn record_focus_ring(mut ring: PaintedFocusRing, window: &Window, cx: &mut App) {
    let visible = ring.bounds.intersect(&window.content_mask().bounds);
    if !visible.is_empty() {
        ring.bounds = visible;
        cx.default_global::<Tracker>().focus_rings.push(ring);
    }
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
#[inline(always)]
pub fn record_focus_ring(_: PaintedFocusRing, _: &Window, _: &mut App) {}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn record_slant(mut slant: PaintedSlant, window: &Window, cx: &mut App) {
    let visible = slant.bounds.intersect(&window.content_mask().bounds);
    if !visible.is_empty() {
        slant.bounds = visible;
        cx.default_global::<Tracker>().slants.push(slant);
    }
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
#[inline(always)]
pub fn record_slant(_: PaintedSlant, _: &Window, _: &mut App) {}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn record_spinner(bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
    if !cx.reduce_motion() && !bounds.intersect(&window.content_mask().bounds).is_empty() {
        cx.default_global::<Tracker>().spinners += 1;
    }
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
#[inline(always)]
pub fn record_spinner(_: Bounds<Pixels>, _: &Window, _: &mut App) {}

/// Records what a canvas paints without an element of its own; clipped-out parts are not recorded.
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn record(id: impl Into<SharedString>, bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
    push_visible(id.into(), bounds, None, window, cx);
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
fn push_visible(
    id: SharedString,
    bounds: Bounds<Pixels>,
    hitbox: Option<Hitbox>,
    window: &Window,
    cx: &mut App,
) {
    let visible = bounds.intersect(&window.content_mask().bounds);
    if !visible.is_empty() {
        cx.default_global::<Tracker>().push(Recorded {
            id,
            view: window.current_view(),
            bounds: visible,
            hitbox,
        });
    }
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
#[inline(always)]
pub fn record(_: impl Into<SharedString>, _: Bounds<Pixels>, _: &Window, _: &mut App) {}

/// A cached view's ids: a frame that reuses the view runs none of its probes, so the ones it
/// last drew carry over.
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
#[derive(Clone, Default)]
pub struct Carry(Rc<RefCell<Carried>>);

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
#[derive(Default)]
struct Carried {
    from: usize,
    from_spinners: u32,
    renders: u64,
    ids: Vec<Recorded>,
    spinners: u32,
    deferred: Option<Deferred>,
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
struct Deferred {
    after: usize,
    views: HashSet<EntityId>,
}

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
impl Carry {
    /// `view` between two probes; `renders` counts the view's renders, which stand still on reuse.
    pub fn around(
        &self,
        view: AnyView,
        style: StyleRefinement,
        renders: impl Fn(&App) -> u64 + 'static,
    ) -> impl IntoIterator<Item = AnyElement> {
        let (start, end) = (self.0.clone(), self.0.clone());
        let entity = view.entity_id();
        let probe = |f: Box<dyn FnOnce(&mut App)>| {
            canvas(move |_, _, cx| f(cx), |_, _, _, _| {})
                .absolute()
                .size_0()
                .into_any_element()
        };
        [
            probe(Box::new(move |cx| {
                let t = cx.default_global::<Tracker>();
                let mut carried = start.borrow_mut();
                if let Some(Deferred { after, views }) = carried.deferred.take() {
                    let drawn = t.last.get(after..).unwrap_or_default().iter();
                    let deferred: Vec<Recorded> =
                        drawn.filter(|r| views.contains(&r.view)).cloned().collect();
                    carried.ids.extend(deferred);
                }
                carried.from = t.order.len();
                carried.from_spinners = t.spinners;
            })),
            view.cached(style).into_any_element(),
            probe(Box::new(move |cx| {
                let now = renders(cx);
                let mut carried = end.borrow_mut();
                let t = cx.default_global::<Tracker>();
                if now == carried.renders {
                    carried.ids.iter().cloned().for_each(|r| t.push(r));
                    t.spinners += carried.spinners;
                } else {
                    let drawn = t.order.get(carried.from..).unwrap_or_default();
                    carried.ids = drawn.to_vec();
                    carried.spinners = t.spinners.saturating_sub(carried.from_spinners);
                    carried.deferred = Some(Deferred {
                        after: t.order.len(),
                        views: drawn.iter().map(|r| r.view).chain([entity]).collect(),
                    });
                    carried.renders = now;
                }
            })),
        ]
    }
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
#[derive(Clone, Default)]
pub struct Carry(());

#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
impl Carry {
    #[inline(always)]
    pub fn around(
        &self,
        view: AnyView,
        style: StyleRefinement,
        _: impl Fn(&App) -> u64 + 'static,
    ) -> impl IntoIterator<Item = AnyElement> {
        [view.cached(style).into_any_element()]
    }
}

/// `el` must be positioned (`relative` or `absolute`): the probe fills its padding box. Clipped-out parts
/// are not recorded, so a row scrolled out of its list is absent.
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
pub fn tracked<E: ParentElement + Styled>(id: impl Into<SharedString>, el: E) -> E {
    let id = id.into();
    el.child(
        canvas(
            move |bounds, window, cx| {
                // WHY: a Normal hitbox blocks nothing, and lets `aim` see what lies over `el`.
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                push_visible(id, bounds, Some(hitbox), window, cx);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
#[inline(always)]
pub fn tracked<E: ParentElement + Styled>(_: impl Into<SharedString>, el: E) -> E {
    el
}

/// Like `tracked`, skipping id construction when tracking is compiled out.
#[inline(always)]
pub fn tracked_with<S: Into<SharedString>, E: ParentElement + Styled>(
    id: impl FnOnce() -> S,
    el: E,
) -> E {
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    {
        tracked(id(), el)
    }
    #[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
    {
        let _ = id;
        el
    }
}

/// A `title` attribute: the tooltip `find` reaches as `tooltip:<text>`.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| {
        let text = text.clone();
        Tooltip::element(move |_, _| {
            tracked_with(
                || format!("tooltip:{text}"),
                div().relative().child(text.clone()),
            )
        })
        .build(window, cx)
    }
}

const BESIDE_GAP: f32 = 12.0;

pub fn beside_tip(
    key: Option<crate::icon::Key>,
    text: impl Into<SharedString>,
    t: crate::theme::Tokens,
) -> AnyElement {
    let text: SharedString = text.into();
    let bubble = tracked_with(
        || format!("tooltip:{text}"),
        div()
            .relative()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .px(zpx(10.0))
            .py(zpx(6.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .text_color(t.ink)
            .typed(Type::Ui)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .children(key.map(|key| {
                div()
                    .text_color(t.ink_dim)
                    .child(crate::icon::icon(key, crate::icon::Size::Sm))
            }))
            .child(text.clone())
            .child(crate::popover::caret_centred(
                crate::popover::Border::Left,
                t.panel,
                t.edge,
            )),
    );
    crate::popover::float(
        crate::popover::Layer::Page,
        crate::popover::Place::After,
        zpx(BESIDE_GAP),
        bubble,
    )
    .into_any_element()
}

/// A popup menu item that `find` and `click` reach by `id`; gpui-component keys its own by index.
pub fn menu_item(id: impl Into<SharedString>, label: impl Into<SharedString>) -> PopupMenuItem {
    item(id.into(), label.into(), false)
}

/// `ContextMenuItem`'s `danger`.
pub fn danger_menu_item(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
) -> PopupMenuItem {
    item(id.into(), label.into(), true)
}

/// `ContextMenu`'s `min-w-44`; the ring gpui-component draws outside the menu adds the last 2px.
pub fn sized_menu(menu: PopupMenu, window: &Window) -> PopupMenu {
    menu.min_w(zpx(174.0).to_pixels(window.rem_size()))
}

/// `menu_item` with its own content in place of the label.
pub fn menu_row(
    id: impl Into<SharedString>,
    content: impl Fn(&App) -> AnyElement + 'static,
) -> PopupMenuItem {
    row(id.into(), false, content)
}

pub fn disabled_menu_item(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    hint: impl Into<SharedString>,
) -> PopupMenuItem {
    let (id, label, hint) = (id.into(), label.into(), hint.into());
    PopupMenuItem::element(move |_, cx| {
        let t = tokens(cx);
        let el = div()
            .relative()
            .flex_1()
            .flex()
            .flex_col()
            .mx(zpx(-8.0))
            .mb(zpx(-2.0))
            .px(zpx(10.0))
            .py(zpx(6.0))
            .rounded(zpx(3.0))
            .typed(Type::Body)
            .text_color(t.ink)
            .opacity(0.5)
            .child(label.clone())
            .child(tracked_with(
                || format!("{id}:hint"),
                div()
                    .relative()
                    .mt(zpx(2.0))
                    .typed(Type::Ui)
                    .text_color(t.warn_ink)
                    .child(hint.clone()),
            ));
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        let el = tracked(id.clone(), el);
        el
    })
    .disabled(true)
}

pub type SubmenuPick = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct SubmenuEntry {
    pub id: SharedString,
    pub label: SharedString,
    pub ticked: bool,
    pub on_pick: Option<SubmenuPick>,
}

pub fn menu_submenu(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    entries: Vec<SubmenuEntry>,
    cx: &mut Context<PopupMenu>,
) -> PopupMenuItem {
    let (id, label) = (id.into(), label.into());
    let hover = cx.new(|_| (false, false));
    cx.observe(&hover, |_, _, cx| cx.notify()).detach();
    let entries = Rc::new(entries);
    PopupMenuItem::element(move |_, cx| {
        let t = tokens(cx);
        let (row_on, sub_on) = *hover.read(cx);
        let open = row_on || sub_on;
        let row_hover = hover.clone();
        let row_click = hover.clone();
        let sub_hover = hover.clone();
        let entries = entries.clone();
        let sub_id = SharedString::from(format!("{id}:submenu"));
        let row_el = div()
            .id(ElementId::Name(id.clone()))
            .relative()
            .flex_1()
            .mx(zpx(-8.0))
            .mb(zpx(-2.0))
            .px(zpx(10.0))
            .py(zpx(6.0))
            .rounded(zpx(3.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(12.0))
            .typed(Type::Body)
            .text_color(t.ink)
            .when(open, |el| el.bg(t.panel_2))
            .hover(move |s| s.bg(t.panel_2))
            .on_hover(move |hovered, _, cx| {
                row_hover.update(cx, |state, cx| {
                    if state.0 != *hovered {
                        state.0 = *hovered;
                        cx.notify();
                    }
                });
            })
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                row_click.update(cx, |state, cx| {
                    if !state.0 {
                        state.0 = true;
                        cx.notify();
                    }
                });
            })
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(div().min_w_0().flex_1().truncate().child(label.clone()))
            .child(
                div()
                    .flex_none()
                    .text_color(t.ink_dim)
                    .child(icon(Key::ChevronRight, IconSize::Xs)),
            )
            .when(open, move |el| {
                el.child(
                    canvas(
                        move |bounds, window, cx| {
                            let t = tokens(cx);
                            let rem = window.rem_size();
                            let min_w = zpx(174.0).to_pixels(rem);
                            let on_left =
                                bounds.right() + min_w + px(16.0) > window.viewport_size().width;
                            let (corner, anchor, offset) = if on_left {
                                (Anchor::TopLeft, Anchor::TopRight, point(px(2.0), px(-4.0)))
                            } else {
                                (Anchor::TopRight, Anchor::TopLeft, point(px(-2.0), px(-4.0)))
                            };
                            let rows: Vec<AnyElement> = entries
                                .iter()
                                .map(|entry| {
                                    let entry_id = entry.id.clone();
                                    let entry_label = entry.label.clone();
                                    let ticked = entry.ticked;
                                    let on_pick = entry.on_pick.clone();
                                    let item_el = div()
                                        .id(ElementId::Name(entry_id.clone()))
                                        .relative()
                                        .w_full()
                                        .px(zpx(10.0))
                                        .py(zpx(6.0))
                                        .rounded(zpx(3.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(zpx(12.0))
                                        .typed(Type::Body)
                                        .text_color(t.ink)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(t.panel_2))
                                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                            cx.stop_propagation();
                                            if let Some(pick) = &on_pick {
                                                pick(window, cx);
                                            }
                                        })
                                        .child(
                                            div().min_w_0().flex_1().truncate().child(entry_label),
                                        )
                                        .when(ticked, |el| {
                                            el.child(
                                                div()
                                                    .flex_none()
                                                    .text_color(t.ink_dim)
                                                    .child(icon(Key::Check, IconSize::Xs)),
                                            )
                                        });
                                    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
                                    let item_el = tracked(entry_id, item_el);
                                    item_el.into_any_element()
                                })
                                .collect();
                            let sub_hover = sub_hover.clone();
                            let wrapper = div()
                                .id(ElementId::Name(sub_id.clone()))
                                .when(on_left, |el| el.pr(zpx(6.0)))
                                .when(!on_left, |el| el.pl(zpx(6.0)))
                                .on_hover(move |hovered, _, cx| {
                                    sub_hover.update(cx, |state, cx| {
                                        if state.1 != *hovered {
                                            state.1 = *hovered;
                                            cx.notify();
                                        }
                                    });
                                })
                                .child(panel(cx).min_w(min_w).occlude().children(rows));
                            let mut placed = deferred(
                                anchored()
                                    .attach(bounds, corner)
                                    .anchor(anchor)
                                    .offset(offset)
                                    .snap_to_window_with_margin(px(8.0))
                                    .child(wrapper),
                            )
                            .with_priority(FLOAT_LAYER + 1)
                            .into_any_element();
                            placed.prepaint_as_root(
                                bounds.origin,
                                AvailableSpace::min_size(),
                                window,
                                cx,
                            );
                            placed
                        },
                        |_, mut placed, window, cx| placed.paint(window, cx),
                    )
                    .absolute()
                    .inset_0(),
                )
            });
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        let row_el = tracked(id.clone(), row_el);
        row_el
    })
}

fn item(id: SharedString, label: SharedString, danger: bool) -> PopupMenuItem {
    row(id, danger, move |_| label.clone().into_any_element())
}

/// `ContextMenuItem`'s row. gpui-component pads each item 8px across and spaces items 2px apart,
/// so the row takes the padding back and hangs 2px into the gap below: rows start 5px in, 30px apart.
fn row(
    id: SharedString,
    danger: bool,
    content: impl Fn(&App) -> AnyElement + 'static,
) -> PopupMenuItem {
    #[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
    let _ = id;
    PopupMenuItem::element(move |_, cx| {
        let t = tokens(cx);
        let el = div()
            .relative()
            .flex_1()
            .mx(zpx(-8.0))
            .mb(zpx(-2.0))
            .px(zpx(10.0))
            .py(zpx(6.0))
            .rounded(zpx(3.0))
            .typed(Type::Body)
            .text_color(if danger { t.bad } else { t.ink })
            .hover(move |s| {
                s.bg(if danger {
                    t.bad.opacity(0.1)
                } else {
                    t.panel_2
                })
            })
            .child(content(cx));
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        let el = tracked(id.clone(), el);
        el
    })
}
