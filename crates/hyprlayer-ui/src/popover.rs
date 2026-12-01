//! Floating panels are a `Popover` (ADR-0006 "Floating panels"): one anchor and one offset.

use gpui::{px, Anchor, AnyElement, App, ElementId, IntoElement, RenderOnce, Window};
use gpui_component::popover::Popover;
use gpui_component::Selectable;

pub fn popover(id: impl Into<ElementId>) -> Popover {
    Popover::new(id).anchor(Anchor::TopLeft).offset(px(4.0))
}

/// Any element as a `Popover::trigger`, which takes only a `Selectable`.
#[derive(IntoElement)]
pub struct Trigger(AnyElement, bool);

pub fn trigger(el: impl IntoElement) -> Trigger {
    Trigger(el.into_any_element(), false)
}

impl Selectable for Trigger {
    fn selected(mut self, selected: bool) -> Self {
        self.1 = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.1
    }
}

impl RenderOnce for Trigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.0
    }
}
