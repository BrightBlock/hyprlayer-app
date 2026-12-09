//! `components/workshop.tsx`'s rows and frame, delegating shared primitives to `hyprlayer-ui`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, ClickEvent, Div, ElementId, FontWeight, InteractiveElement as _, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

pub use crate::error::error_note_raw as error_note;
pub use hyprlayer_ui::card::{empty_state, panel as card, with_code};
pub use hyprlayer_ui::field::{text_area, text_input};
pub use hyprlayer_ui::list_frame::{
    bordered_row, detail_width, editor_at_least, frame, list_card_row, list_header, nav_filter_row,
    nav_group_label, strip_tab, ListCard as Card, LIST_WIDTH, NAV_WIDTH,
};
pub use hyprlayer_ui::note::callout;
pub use hyprlayer_ui::popover::{menu, menu_above, menu_item};
pub use hyprlayer_ui::segmented::{pill_row as segmented, Segment};
pub use hyprlayer_ui::switch::{toggle, toggle_row};

pub type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Ghost,
    Primary,
    Danger,
}

/// `Button`: a busy or disabled one takes no click, so a second press can't race the first.
pub struct Btn {
    pub id: SharedString,
    pub label: SharedString,
    pub variant: Variant,
    pub small: bool,
    pub busy: bool,
    pub disabled: bool,
    pub glyph: Option<Key>,
}

impl Btn {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            variant: Variant::Ghost,
            small: false,
            busy: false,
            disabled: false,
            glyph: None,
        }
    }

    /// An icon before the label, as `<Button><Icon />Label</Button>`.
    pub fn icon(mut self, glyph: Key) -> Self {
        self.glyph = Some(glyph);
        self
    }

    pub fn primary(mut self) -> Self {
        self.variant = Variant::Primary;
        self
    }

    pub fn danger(mut self) -> Self {
        self.variant = Variant::Danger;
        self
    }

    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn render(
        self,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        let inert = self.busy || self.disabled;
        let glyph_size = if self.small { Size::Xs } else { Size::Sm };
        let el = div()
            .id(ElementId::Name(self.id.clone()))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .rounded(zpx(3.0))
            .border_1()
            .font_weight(FontWeight::MEDIUM)
            .map(|el| {
                if self.small {
                    el.h(zpx(24.0)).gap(zpx(6.0)).px(zpx(8.0)).typed(Type::Ui)
                } else {
                    el.gap(zpx(8.0))
                        .px(zpx(12.0))
                        .py(zpx(6.0))
                        .typed(Type::Body)
                }
            })
            .map(|el| match self.variant {
                Variant::Primary => el
                    .border_color(t.accent)
                    .bg(t.accent)
                    .text_color(t.accent_ink)
                    .when(!inert, |el| el.hover(move |s| s.bg(t.accent_hover))),
                Variant::Ghost => el
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .text_color(t.ink)
                    .when(!inert, |el| el.hover(move |s| s.bg(t.edge.opacity(0.6)))),
                Variant::Danger => el
                    .border_color(t.bad.opacity(0.25))
                    .text_color(t.bad_ink)
                    .when(!inert, |el| el.hover(move |s| s.bg(t.bad.opacity(0.1)))),
            })
            .when(inert, |el| el.opacity(0.5))
            .when(!inert, |el| el.cursor_pointer().on_click(on_click))
            .when(self.busy, |el| el.child(icon(Key::Loading, glyph_size)))
            .children(self.glyph.map(|g| icon(g, glyph_size)))
            .child(self.label);
        tracked(self.id, el)
    }
}
