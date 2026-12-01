//! What the extras share: a popover trigger and the spinner.

use std::time::Duration;

use gpui::{
    radians, svg, App, Div, Hsla, IntoElement, RenderOnce, Stateful, Styled as _,
    TimedTransformation, Transformation, Window,
};
use gpui_component::{IconName, IconNamed as _, Selectable};
use hyprlayer_ui::icon::Size;

/// A popover's trigger: an element that only reports whether its popover is open.
#[derive(IntoElement)]
pub(super) struct Trigger(pub Stateful<Div>, pub bool);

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

/// `Spinner size="xs"`: turned by the renderer, so a list of them never re-renders per frame.
pub(super) fn spinner(color: Hsla) -> impl IntoElement {
    svg()
        .path(IconName::LoaderCircle.path())
        .size(Size::Xs.px())
        .flex_none()
        .text_color(color)
        .with_timed_transformation(
            TimedTransformation::rotation(
                Duration::from_secs(1),
                Transformation::rotate(radians(0.0)),
            )
            .with_max_fps(20.),
        )
}
