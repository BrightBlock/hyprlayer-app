//! Floating panels are a `Popover` (ADR-0006 "Floating panels"): one anchor and one offset.

use gpui::{px, Anchor, App, Div, ElementId, IntoElement, RenderOnce, Stateful, Window};
use gpui_component::popover::Popover;
use gpui_component::Selectable;

pub fn popover(id: impl Into<ElementId>) -> Popover {
    Popover::new(id).anchor(Anchor::TopLeft).offset(px(4.0))
}

/// An element a `Popover` opens from, when its owner holds the open state.
#[derive(IntoElement)]
pub struct Trigger(Stateful<Div>, bool);

impl Trigger {
    pub fn new(el: Stateful<Div>) -> Self {
        Self(el, false)
    }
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
