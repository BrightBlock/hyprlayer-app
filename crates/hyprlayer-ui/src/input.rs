//! Text inputs whose placeholder paints in `ink-dim/70` (`ui.tsx:170`), or the screen's own alpha,
//! while `Theme::muted_foreground` stays full `ink-dim` for every other muted control.

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
use std::collections::HashMap;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Element, ElementId, Entity, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, LayoutId, Pixels, RenderOnce, StyleRefinement, Styled, Window,
};
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
use gpui::{Global, SharedString};
use gpui_component::input as base;
use gpui_component::{Disableable, FocusableExt, Sizable, Size, Theme};

use crate::theme::tokens;

pub use gpui_component::input::{
    Enter, Escape, IndentInline, InputEvent, InputState, MoveDown, MoveUp, TextareaState,
};

/// Each placeholder's ink as last laid out, by its text, for the drive bridge and tests.
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
#[derive(Default)]
struct PlaceholderInks(HashMap<SharedString, Hsla>);

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
impl Global for PlaceholderInks {}

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
pub fn placeholder_ink(text: &str, cx: &App) -> Option<Hsla> {
    cx.try_global::<PlaceholderInks>()?.0.get(text).copied()
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
#[inline(always)]
pub fn placeholder_ink(_: &str, _: &App) -> Option<Hsla> {
    None
}

/// Whether each input, by its placeholder, draws gpui-component's focus ring, as last rendered.
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
#[derive(Default)]
struct FocusRings(HashMap<SharedString, bool>);

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
impl Global for FocusRings {}

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
pub fn focus_ring(text: &str, cx: &App) -> Option<bool> {
    cx.try_global::<FocusRings>()?.0.get(text).copied()
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
#[inline(always)]
pub fn focus_ring(_: &str, _: &App) -> Option<bool> {
    None
}

/// `ui.tsx`'s `placeholder:text-ink-dim/70`.
const PLACEHOLDER_ALPHA: f32 = 0.7;

struct PlaceholderScope {
    el: AnyElement,
    #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
    placeholder: SharedString,
    alpha: f32,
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
        let ink = tokens(cx).ink_dim.opacity(self.alpha);
        Theme::global_mut(cx).colors.muted_foreground = ink;
        let id = self.el.request_layout(window, cx);
        Theme::global_mut(cx).colors.muted_foreground = previous;
        #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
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
    #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
    state: Entity<InputState>,
    alpha: f32,
}

impl Input {
    pub fn new(state: &Entity<InputState>) -> Self {
        Self {
            inner: base::Input::new(state),
            #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
            state: state.clone(),
            alpha: PLACEHOLDER_ALPHA,
        }
    }

    /// The placeholder's ink as a fraction of `ink-dim`, for a screen whose Tauri class differs.
    pub fn placeholder_alpha(self, alpha: f32) -> Self {
        Self { alpha, ..self }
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
        #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
        let placeholder = {
            let placeholder = self.state.read(cx).presentation().placeholder().clone();
            cx.default_global::<FocusRings>()
                .0
                .insert(placeholder.clone(), self.inner.is_focus_ring_enabled());
            placeholder
        };
        #[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
        let _ = cx;
        PlaceholderScope {
            #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
            placeholder,
            el: self.inner.into_any_element(),
            alpha: self.alpha,
        }
    }
}

#[derive(IntoElement)]
pub struct Textarea {
    inner: base::Textarea,
    #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
    state: Entity<TextareaState>,
    alpha: f32,
}

impl Textarea {
    pub fn new(state: &Entity<TextareaState>) -> Self {
        Self {
            inner: base::Textarea::new(state),
            #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
            state: state.clone(),
            alpha: PLACEHOLDER_ALPHA,
        }
    }

    /// The placeholder's ink as a fraction of `ink-dim`, for a screen whose Tauri class differs.
    pub fn placeholder_alpha(self, alpha: f32) -> Self {
        Self { alpha, ..self }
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
        #[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
        let _ = cx;
        PlaceholderScope {
            #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
            placeholder: self.state.read(cx).presentation().placeholder().clone(),
            el: self.inner.into_any_element(),
            alpha: self.alpha,
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{div, AppContext as _, Context, ParentElement as _, Render, TestAppContext};

    use super::*;
    use crate::theme::{self, Tokens};

    struct FieldView(Entity<InputState>);

    impl Render for FieldView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(Input::new(&self.0).focus_ring(false))
        }
    }

    #[gpui::test]
    fn input_records_placeholder_ink_and_focus_ring(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(theme::Mode::Dark, Tokens::dark(), cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder("type here"));
            FieldView(state)
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.read(|cx| {
            assert_eq!(
                placeholder_ink("type here", cx),
                Some(tokens(cx).ink_dim.opacity(PLACEHOLDER_ALPHA))
            );
            assert_eq!(focus_ring("type here", cx), Some(false));
        });
    }
}
