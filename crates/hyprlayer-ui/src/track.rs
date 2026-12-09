//! Each tracked element's visible window bounds by id, re-recorded every frame, so the drive
//! bridge and tests can find, click and list what is painted.

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
use std::cell::RefCell;
use std::collections::BTreeMap;
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
use std::rc::Rc;

use gpui::{
    canvas, div, AnyElement, AnyView, App, Bounds, Global, InteractiveElement, IntoElement,
    ParentElement, Pixels, SharedString, Styled, Window,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::tooltip::Tooltip;

use crate::scale::zpx;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed};

/// Whether drive-bridge/test tracking is compiled into this build.
pub const ENABLED: bool = cfg!(any(debug_assertions, feature = "drive-bridge", test));

/// Runtime bounds for the few production targets a tour step can point at. Inactive frames attach
/// no canvases and leave the map empty.
#[derive(Default)]
pub struct Anchors {
    active: bool,
    bounds: BTreeMap<SharedString, Bounds<Pixels>>,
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
                let visible = bounds.intersect(&window.content_mask().bounds);
                if !visible.is_empty() {
                    cx.default_global::<Anchors>().bounds.insert(id, visible);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

/// Bounds by id, and the ids in the order this frame recorded them.
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
#[derive(Default)]
pub struct Tracker(BTreeMap<SharedString, Bounds<Pixels>>, Vec<SharedString>);

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
impl Global for Tracker {}

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
impl Tracker {
    /// Called by the root view at the top of its render, before this frame's elements record.
    pub fn clear(cx: &mut App) {
        let t = cx.default_global::<Self>();
        t.0.clear();
        t.1.clear();
    }

    pub fn find(cx: &App, id: &str) -> Option<Bounds<Pixels>> {
        cx.try_global::<Self>()?.0.get(id).copied()
    }

    pub fn ids(cx: &App) -> Vec<(SharedString, Bounds<Pixels>)> {
        cx.try_global::<Self>()
            .map(|t| t.0.iter().map(|(k, v)| (k.clone(), *v)).collect())
            .unwrap_or_default()
    }
}

/// Zero-cost placeholder when tracking is compiled out of release builds.
#[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
#[derive(Default)]
pub struct Tracker(());

#[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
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
}

/// Records what a canvas paints without an element of its own; clipped-out parts are not recorded.
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
pub fn record(id: impl Into<SharedString>, bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
    let visible = bounds.intersect(&window.content_mask().bounds);
    if !visible.is_empty() {
        let (t, id) = (cx.default_global::<Tracker>(), id.into());
        t.1.push(id.clone());
        t.0.insert(id, visible);
    }
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
#[inline(always)]
pub fn record(_: impl Into<SharedString>, _: Bounds<Pixels>, _: &Window, _: &mut App) {}

/// A cached view's ids: a frame that reuses the view runs none of its probes, so the ones it
/// last drew carry over.
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
#[derive(Clone, Default)]
pub struct Carry(Rc<RefCell<Carried>>);

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
#[derive(Default)]
struct Carried {
    from: usize,
    renders: u64,
    ids: Vec<(SharedString, Bounds<Pixels>)>,
}

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
impl Carry {
    /// `view` between two probes; `renders` counts the view's renders, which stand still on reuse.
    pub fn around(
        &self,
        view: AnyElement,
        renders: impl Fn(&App) -> u64 + 'static,
    ) -> impl IntoIterator<Item = AnyElement> {
        let (start, end) = (self.0.clone(), self.0.clone());
        let probe = |f: Box<dyn FnOnce(&mut App)>| {
            canvas(move |_, _, cx| f(cx), |_, _, _, _| {})
                .absolute()
                .size_0()
                .into_any_element()
        };
        [
            probe(Box::new(move |cx| {
                start.borrow_mut().from = cx.default_global::<Tracker>().1.len();
            })),
            view,
            probe(Box::new(move |cx| {
                let now = renders(cx);
                let mut carried = end.borrow_mut();
                let t = cx.default_global::<Tracker>();
                if now == carried.renders {
                    t.0.extend(carried.ids.iter().cloned());
                } else {
                    carried.ids = (t.1.get(carried.from..).unwrap_or_default().iter())
                        .filter_map(|id| t.0.get(id).map(|b| (id.clone(), *b)))
                        .collect();
                    carried.renders = now;
                }
            })),
        ]
    }
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
#[derive(Clone, Default)]
pub struct Carry(());

#[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
impl Carry {
    #[inline(always)]
    pub fn around(
        &self,
        view: AnyElement,
        _: impl Fn(&App) -> u64 + 'static,
    ) -> impl IntoIterator<Item = AnyElement> {
        [view]
    }
}

/// `el` must be positioned (`relative` or `absolute`): the probe fills its padding box. Clipped-out parts
/// are not recorded, so a row scrolled out of its list is absent.
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
pub fn tracked<E: ParentElement + Styled>(id: impl Into<SharedString>, el: E) -> E {
    let id = id.into();
    el.child(
        canvas(
            move |bounds, window, cx| record(id, bounds, window, cx),
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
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
    #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
    {
        tracked(id(), el)
    }
    #[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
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
    #[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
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
        #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
        let el = tracked(id.clone(), el);
        el
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use gpui::{
        px, AppContext as _, Context, Entity, Render, StyleRefinement, TestAppContext,
        VisualTestContext,
    };

    use super::*;

    struct CachedChild {
        renders: Rc<Cell<u64>>,
    }

    impl Render for CachedChild {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            tracked(
                "cached-row",
                div().relative().w(px(80.)).h(px(24.)).child("row"),
            )
        }
    }

    struct TrackHost {
        child: Entity<CachedChild>,
        renders: Rc<Cell<u64>>,
        carry: Carry,
        anchor_active: bool,
    }

    impl Render for TrackHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            Tracker::clear(cx);
            Anchors::begin(cx, self.anchor_active);
            let renders = self.renders.clone();
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(tracked("direct", div().relative().w(px(100.)).h(px(30.))))
                .child(tracked_with(
                    || format!("fmt:{}", 1),
                    div().relative().w(px(60.)).h(px(20.)),
                ))
                .child(anchor(
                    "tour-target",
                    div().relative().w(px(120.)).h(px(40.)),
                    cx,
                ))
                .children(
                    self.carry.around(
                        AnyView::from(self.child.clone())
                            .cached(StyleRefinement::default().w(px(80.)).h(px(24.)))
                            .into_any_element(),
                        move |_| renders.get(),
                    ),
                )
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn tracker_and_carry_record_visible_bounds(cx: &mut TestAppContext) {
        const { assert!(ENABLED) };
        let renders = Rc::new(Cell::new(0));
        let (host, cx) = cx.add_window_view(|_, cx| {
            let child = cx.new(|_| CachedChild {
                renders: renders.clone(),
            });
            TrackHost {
                child,
                renders: renders.clone(),
                carry: Carry::default(),
                anchor_active: false,
            }
        });
        draw(cx);
        assert_eq!(renders.get(), 1);
        cx.read(|cx| {
            let ids: Vec<SharedString> = Tracker::ids(cx).into_iter().map(|(id, _)| id).collect();
            assert!(ids.iter().any(|id| id == "direct"));
            assert!(ids.iter().any(|id| id == "fmt:1"));
            assert!(ids.iter().any(|id| id == "cached-row"));
            assert_eq!(
                Tracker::find(cx, "direct").map(|b| b.size),
                Some(gpui::size(px(100.), px(30.)))
            );
        });

        // Re-render only the host so the cached child is reused and Carry restores its id.
        host.update(cx, |_, cx| cx.notify());
        draw(cx);
        assert_eq!(renders.get(), 1);
        cx.read(|cx| {
            assert!(Tracker::find(cx, "cached-row").is_some());
        });
    }

    #[gpui::test]
    fn anchors_only_record_while_active(cx: &mut TestAppContext) {
        let renders = Rc::new(Cell::new(0));
        let (host, cx) = cx.add_window_view(|_, cx| {
            let child = cx.new(|_| CachedChild {
                renders: renders.clone(),
            });
            TrackHost {
                child,
                renders: renders.clone(),
                carry: Carry::default(),
                anchor_active: false,
            }
        });
        draw(cx);
        cx.read(|cx| {
            assert!(!Anchors::active(cx));
            assert_eq!(Anchors::find(cx, "tour-target"), None);
        });

        host.update(cx, |h, cx| {
            h.anchor_active = true;
            cx.notify();
        });
        draw(cx);
        cx.read(|cx| {
            assert!(Anchors::active(cx));
            assert_eq!(
                Anchors::find(cx, "tour-target").map(|b| b.size),
                Some(gpui::size(px(120.), px(40.)))
            );
        });

        host.update(cx, |h, cx| {
            h.anchor_active = false;
            cx.notify();
        });
        draw(cx);
        cx.read(|cx| {
            assert!(!Anchors::active(cx));
            assert_eq!(Anchors::find(cx, "tour-target"), None);
        });
    }
}
