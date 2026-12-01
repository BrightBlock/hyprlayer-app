//! What the extras share: a popover trigger, the spinner and the row actions.

use std::time::Duration;

use gpui::{
    div, radians, svg, App, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, SharedString, Stateful, Styled as _, TimedTransformation,
    Transformation, Window,
};
use gpui_component::{IconName, IconNamed as _, Selectable};
use hyprlayer_ui::icon::Size;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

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

/// `ROW_ACTION` and `ROW_ACTION_DANGER`.
pub(super) fn row_action(
    id: impl Into<SharedString>,
    label: &'static str,
    danger: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .h(zpx(24.))
            .flex_none()
            .flex()
            .items_center()
            .rounded(zpx(3.))
            .border_1()
            .border_color(if danger { t.bad.opacity(0.4) } else { t.edge })
            .bg(t.panel)
            .px(zpx(8.))
            .typed(Type::UiSm)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if danger { t.bad_ink } else { t.ink_2 })
            .cursor_pointer()
            .hover(move |s| {
                if danger {
                    s.bg(t.bad.opacity(0.1))
                } else {
                    s.bg(t.edge.opacity(0.5))
                }
            })
            .child(label),
    )
}
