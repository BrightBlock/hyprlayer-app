//! Each tracked element's visible window bounds by id, re-recorded every frame, so the drive
//! bridge and tests can find, click and list what is painted.

use std::collections::BTreeMap;

use gpui::{canvas, App, Bounds, Global, ParentElement, Pixels, SharedString, Styled, Window};

#[derive(Default)]
pub struct Tracker(BTreeMap<SharedString, Bounds<Pixels>>);

impl Global for Tracker {}

impl Tracker {
    /// Called by the root view at the top of its render, before this frame's elements record.
    pub fn clear(cx: &mut App) {
        cx.default_global::<Self>().0.clear();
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

/// Records what a canvas paints without an element of its own; clipped-out parts are not recorded.
pub fn record(id: impl Into<SharedString>, bounds: Bounds<Pixels>, window: &Window, cx: &mut App) {
    let visible = bounds.intersect(&window.content_mask().bounds);
    if !visible.is_empty() {
        cx.default_global::<Tracker>().0.insert(id.into(), visible);
    }
}

/// `el` must be positioned (`relative` or `absolute`): the probe fills its padding box. Clipped-out parts
/// are not recorded, so a row scrolled out of its list is absent.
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
