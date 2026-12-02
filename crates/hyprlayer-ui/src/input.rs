//! Text inputs whose placeholder paints in `ink-dim/70` (`ui.tsx:170`) while `Theme::muted_foreground`
//! stays full `ink-dim` for every other muted control.

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Element, ElementId, Entity, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, RenderOnce, StyleRefinement, Styled, Window,
};
use gpui_component::input as base;
use gpui_component::{Disableable, FocusableExt, Sizable, Size, Theme};

use crate::theme::tokens;

pub use gpui_component::input::{
    Enter, Escape, IndentInline, InputEvent, InputState, MoveDown, MoveUp, TextareaState,
};

struct PlaceholderScope(AnyElement);

impl Element for PlaceholderScope {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let previous = Theme::global(cx).colors.muted_foreground;
        Theme::global_mut(cx).colors.muted_foreground = tokens(cx).ink_dim.opacity(0.7);
        let id = self.0.request_layout(window, cx);
        Theme::global_mut(cx).colors.muted_foreground = previous;
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let _ = self.0.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(window, cx);
    }
}

#[derive(IntoElement)]
pub struct Input(base::Input);

impl Input {
    pub fn new(state: &Entity<InputState>) -> Self {
        Self(base::Input::new(state))
    }

    pub fn appearance(self, appearance: bool) -> Self {
        Self(self.0.appearance(appearance))
    }

    pub fn bordered(self, bordered: bool) -> Self {
        Self(self.0.bordered(bordered))
    }

    pub fn focus_bordered(self, focus_bordered: bool) -> Self {
        Self(self.0.focus_bordered(focus_bordered))
    }

    pub fn prefix(self, prefix: impl IntoElement) -> Self {
        Self(self.0.prefix(prefix))
    }

    pub fn suffix(self, suffix: impl IntoElement) -> Self {
        Self(self.0.suffix(suffix))
    }

    pub fn disabled(self, disabled: bool) -> Self {
        Self(self.0.disabled(disabled))
    }
}

impl FocusableExt for Input {
    fn focus_ring(self, enabled: bool) -> Self {
        Self(self.0.focus_ring(enabled))
    }

    fn is_focus_ring_enabled(&self) -> bool {
        self.0.is_focus_ring_enabled()
    }
}

impl Sizable for Input {
    fn with_size(self, size: impl Into<Size>) -> Self {
        Self(self.0.with_size(size))
    }
}

impl Disableable for Input {
    fn disabled(self, disabled: bool) -> Self {
        Self(self.0.disabled(disabled))
    }
}

impl Styled for Input {
    fn style(&mut self) -> &mut StyleRefinement {
        self.0.style()
    }
}

impl RenderOnce for Input {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        PlaceholderScope(self.0.into_any_element())
    }
}

#[derive(IntoElement)]
pub struct Textarea(base::Textarea);

impl Textarea {
    pub fn new(state: &Entity<TextareaState>) -> Self {
        Self(base::Textarea::new(state))
    }

    pub fn appearance(self, appearance: bool) -> Self {
        Self(self.0.appearance(appearance))
    }

    pub fn bordered(self, bordered: bool) -> Self {
        Self(self.0.bordered(bordered))
    }

    pub fn on_paste(
        self,
        handler: impl Fn(&ClipboardItem, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        Self(self.0.on_paste(handler))
    }
}

impl Disableable for Textarea {
    fn disabled(self, disabled: bool) -> Self {
        Self(self.0.disabled(disabled))
    }
}

impl Styled for Textarea {
    fn style(&mut self) -> &mut StyleRefinement {
        self.0.style()
    }
}

impl RenderOnce for Textarea {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        PlaceholderScope(self.0.into_any_element())
    }
}
