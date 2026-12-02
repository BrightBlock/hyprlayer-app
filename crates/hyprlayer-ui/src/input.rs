//! Text inputs whose placeholder paints in `ink-dim/70` (`ui.tsx:170`) while `Theme::muted_foreground`
//! stays full `ink-dim` for every other muted control.

use std::collections::HashMap;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Element, ElementId, Entity, Global, GlobalElementId,
    Hsla, InspectorElementId, IntoElement, LayoutId, Pixels, RenderOnce, SharedString,
    StyleRefinement, Styled, Window,
};
use gpui_component::input as base;
use gpui_component::{Disableable, FocusableExt, Sizable, Size, Theme};

use crate::theme::tokens;

pub use gpui_component::input::{
    Enter, Escape, IndentInline, InputEvent, InputState, MoveDown, MoveUp, TextareaState,
};

/// Each placeholder's ink as last laid out, by its text, for the drive bridge and tests.
#[derive(Default)]
struct PlaceholderInks(HashMap<SharedString, Hsla>);

impl Global for PlaceholderInks {}

pub fn placeholder_ink(text: &str, cx: &App) -> Option<Hsla> {
    cx.try_global::<PlaceholderInks>()?.0.get(text).copied()
}

struct PlaceholderScope {
    el: AnyElement,
    placeholder: SharedString,
}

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
        let ink = tokens(cx).ink_dim.opacity(0.7);
        Theme::global_mut(cx).colors.muted_foreground = ink;
        let id = self.el.request_layout(window, cx);
        Theme::global_mut(cx).colors.muted_foreground = previous;
        cx.default_global::<PlaceholderInks>()
            .0
            .insert(self.placeholder.clone(), ink);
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
        let _ = self.el.prepaint(window, cx);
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
        self.el.paint(window, cx);
    }
}

#[derive(IntoElement)]
pub struct Input {
    inner: base::Input,
    state: Entity<InputState>,
}

impl Input {
    pub fn new(state: &Entity<InputState>) -> Self {
        Self {
            inner: base::Input::new(state),
            state: state.clone(),
        }
    }

    fn map(self, f: impl FnOnce(base::Input) -> base::Input) -> Self {
        Self {
            inner: f(self.inner),
            ..self
        }
    }

    pub fn appearance(self, appearance: bool) -> Self {
        self.map(|i| i.appearance(appearance))
    }

    pub fn bordered(self, bordered: bool) -> Self {
        self.map(|i| i.bordered(bordered))
    }

    pub fn focus_bordered(self, focus_bordered: bool) -> Self {
        self.map(|i| i.focus_bordered(focus_bordered))
    }

    pub fn prefix(self, prefix: impl IntoElement) -> Self {
        self.map(|i| i.prefix(prefix))
    }

    pub fn suffix(self, suffix: impl IntoElement) -> Self {
        self.map(|i| i.suffix(suffix))
    }

    pub fn disabled(self, disabled: bool) -> Self {
        self.map(|i| i.disabled(disabled))
    }
}

impl FocusableExt for Input {
    fn focus_ring(self, enabled: bool) -> Self {
        self.map(|i| i.focus_ring(enabled))
    }

    fn is_focus_ring_enabled(&self) -> bool {
        self.inner.is_focus_ring_enabled()
    }
}

impl Sizable for Input {
    fn with_size(self, size: impl Into<Size>) -> Self {
        self.map(|i| i.with_size(size))
    }
}

impl Disableable for Input {
    fn disabled(self, disabled: bool) -> Self {
        self.map(|i| i.disabled(disabled))
    }
}

impl Styled for Input {
    fn style(&mut self) -> &mut StyleRefinement {
        self.inner.style()
    }
}

impl RenderOnce for Input {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        PlaceholderScope {
            placeholder: self.state.read(cx).presentation().placeholder().clone(),
            el: self.inner.into_any_element(),
        }
    }
}

#[derive(IntoElement)]
pub struct Textarea {
    inner: base::Textarea,
    state: Entity<TextareaState>,
}

impl Textarea {
    pub fn new(state: &Entity<TextareaState>) -> Self {
        Self {
            inner: base::Textarea::new(state),
            state: state.clone(),
        }
    }

    fn map(self, f: impl FnOnce(base::Textarea) -> base::Textarea) -> Self {
        Self {
            inner: f(self.inner),
            ..self
        }
    }

    pub fn appearance(self, appearance: bool) -> Self {
        self.map(|i| i.appearance(appearance))
    }

    pub fn bordered(self, bordered: bool) -> Self {
        self.map(|i| i.bordered(bordered))
    }

    pub fn on_paste(
        self,
        handler: impl Fn(&ClipboardItem, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.map(|i| i.on_paste(handler))
    }
}

impl Disableable for Textarea {
    fn disabled(self, disabled: bool) -> Self {
        self.map(|i| i.disabled(disabled))
    }
}

impl Styled for Textarea {
    fn style(&mut self) -> &mut StyleRefinement {
        self.inner.style()
    }
}

impl RenderOnce for Textarea {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        PlaceholderScope {
            placeholder: self.state.read(cx).presentation().placeholder().clone(),
            el: self.inner.into_any_element(),
        }
    }
}
