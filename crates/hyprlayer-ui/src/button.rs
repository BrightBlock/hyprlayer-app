//! Buttons recede into their surface (bordered, panel-2 on hover); only a committing action is
//! filled, and a destructive one is red (ADR-0006 "Icon buttons", the subtle-chrome rule).

use std::rc::Rc;

use crate::scale::zpx;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, InteractiveElement, IntoElement as _,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement as _, Styled, Window, div,
};
use gpui_component::Sizable as _;
use gpui_component::button::Button;

use crate::icon::{Key, Size, icon, spinner};
pub use crate::slanted::ButtonFrame;
use crate::slanted::faded_ink;
use crate::theme::{Ground, tokens};
use crate::track::tracked;
use crate::type_scale::{Type, Typed};

pub type Click = Rc<dyn Fn(&mut Window, &mut App)>;
pub type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

pub fn click(f: impl Fn(&mut Window, &mut App) + 'static) -> Click {
    Rc::new(f)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Subtle,
    /// `Button`'s default `ghost`: bordered on panel-2.
    Ghost,
    Primary,
    Accent,
    Danger,
}

/// A positioned 28px button labelled like `Button size="sm"`; the caller adds `on_click`.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: Variant,
    ground: Ground,
    cx: &App,
) -> ButtonFrame {
    frame(id, variant, ground, cx).child(label.into())
}

/// `button` with a leading icon, as `<Button><Icon size="sm" />label</Button>`.
pub fn with_icon(
    id: impl Into<ElementId>,
    key: Key,
    label: impl Into<SharedString>,
    variant: Variant,
    ground: Ground,
    cx: &App,
) -> ButtonFrame {
    frame(id, variant, ground, cx)
        .child(icon(key, Size::Sm))
        .child(label.into())
}

/// An unlabelled `button`; the caller adds its children, as a busy one's spinner first.
pub fn bare(id: impl Into<ElementId>, variant: Variant, ground: Ground, cx: &App) -> ButtonFrame {
    frame(id, variant, ground, cx)
}

pub fn cta(id: impl Into<ElementId>, enabled: bool, cx: &App) -> ButtonFrame {
    ButtonFrame::slanted(id, 38.0, !enabled, cx)
        .relative()
        .h(zpx(38.0))
        .px(zpx(16.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(zpx(8.0))
        .typed(Type::Body)
        .font_weight(FontWeight::SEMIBOLD)
}

fn frame(id: impl Into<ElementId>, variant: Variant, ground: Ground, cx: &App) -> ButtonFrame {
    let t = tokens(cx);
    let fill = t.fill(ground);
    if variant == Variant::Primary {
        return ButtonFrame::slanted(id, 28.0, false, cx)
            .relative()
            .h(zpx(28.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(zpx(6.0))
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM);
    }
    let base = ButtonFrame::square(id)
        .relative()
        .h(zpx(28.0))
        .px(zpx(12.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(zpx(6.0))
        .rounded(zpx(3.0))
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer();
    match variant {
        Variant::Subtle => base
            .border_1()
            .border_color(t.edge)
            .text_color(t.ink)
            .hover(move |s| s.bg(fill)),
        Variant::Ghost => base
            .border_1()
            .border_color(t.edge)
            .bg(fill)
            .text_color(t.ink)
            .hover(move |s| s.bg(t.edge.opacity(0.6))),
        Variant::Accent => base
            .bg(t.accent)
            .text_color(t.accent_ink)
            .hover(move |s| s.bg(t.accent_hover)),
        Variant::Danger => base
            .bg(t.bad)
            .text_color(gpui::white())
            .hover(move |s| s.opacity(0.9)),
        Variant::Primary => unreachable!(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Primary,
    Ghost,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    Sm,
    Md,
}

/// `<Button variant size>` from `ui.tsx`: md is `px-3 py-1.5 text-body`, sm `h-6 px-2 text-ui`.
pub fn web_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    look: Look,
    scale: Scale,
    cx: &App,
) -> ButtonFrame {
    web_button_state(id, label, look, scale, false, false, cx)
}

/// `web_button` with `Button`'s `busy` (a spinner before the label) and `disabled`, both at half
/// opacity without hover; the caller leaves `on_click` off while either holds.
pub fn web_button_state(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    look: Look,
    scale: Scale,
    busy: bool,
    disabled: bool,
    cx: &App,
) -> ButtonFrame {
    let t = tokens(cx);
    let inert = busy || disabled;
    if look == Look::Primary {
        let (default_h, spin) = match scale {
            Scale::Md => (32.0, Size::Sm),
            Scale::Sm => (24.0, Size::Xs),
        };
        let base = ButtonFrame::slanted(id, default_h, inert, cx)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .font_weight(FontWeight::MEDIUM);
        let sized = match scale {
            Scale::Md => base
                .px(zpx(12.0))
                .py(zpx(7.0))
                .gap(zpx(8.0))
                .typed(Type::Body),
            Scale::Sm => base.h(zpx(24.0)).px(zpx(8.0)).gap(zpx(6.0)).typed(Type::Ui),
        };
        return sized
            .when(busy, |b| b.child(spinner(spin, faded_ink(&t))))
            .child(label.into());
    }
    let (sized, spin) = match scale {
        Scale::Md => (
            ButtonFrame::square(id)
                .px(zpx(12.0))
                .py(zpx(6.0))
                .gap(zpx(8.0))
                .typed(Type::Body),
            Size::Sm,
        ),
        Scale::Sm => (
            ButtonFrame::square(id)
                .h(zpx(24.0))
                .px(zpx(8.0))
                .gap(zpx(6.0))
                .typed(Type::Ui),
            Size::Xs,
        ),
    };
    let base = sized
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .rounded(zpx(3.0))
        .border_1()
        .font_weight(FontWeight::MEDIUM)
        .when(!inert, |b| {
            b.cursor_pointer()
                .on_any_mouse_down(|_, window, _| window.prevent_default())
        })
        .when(inert, |b| b.opacity(0.5));
    let (border, bg, ink, hover) = match look {
        Look::Ghost => (t.edge, Some(t.panel_2), t.ink, t.edge.opacity(0.6)),
        Look::Danger => (t.bad.opacity(0.25), None, t.bad_ink, t.bad.opacity(0.1)),
        Look::Primary => unreachable!(),
    };
    base.border_color(border)
        .when_some(bg, |b, bg| b.bg(bg))
        .text_color(ink)
        .when(!inert, |b| b.hover(move |s| s.bg(hover)))
        .when(busy, |b| b.child(spinner(spin, ink)))
        .child(label.into())
}

/// `IconButton`, the 32px chrome tier; the caller adds the glyph and, unless `disabled`, `on_click`.
pub fn icon_button(
    id: impl Into<ElementId>,
    active: bool,
    disabled: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let base = div()
        .id(id)
        .relative()
        .size(zpx(32.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(zpx(3.0));
    match (active, disabled) {
        (true, _) => base.bg(t.panel_2).text_color(t.ink).cursor_pointer(),
        (false, true) => base.text_color(t.ink_dim),
        (false, false) => base
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(t.panel_2).text_color(t.ink)),
    }
    .when(disabled, |b| b.opacity(0.5))
}

/// `Button size="sm"`'s `h-6 px-2`.
pub fn sm<E: Styled>(button: E) -> E {
    button.h(zpx(24.0)).px(zpx(8.0))
}

pub fn small(button: Button, label: impl Into<SharedString>) -> Button {
    let label = label.into();
    button.small().accessibility_label(label.clone()).child(
        div()
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .child(label),
    )
}

/// 32px tracked ghost button (`settings/ui.rs` `button`).
pub fn ghost_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    icon_label_button(id, None, label, disabled, on, cx)
}

/// 32px tracked ghost button with an optional leading small glyph.
pub fn icon_label_button(
    id: impl Into<SharedString>,
    key: Option<Key>,
    label: impl Into<SharedString>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .typed(Type::Body)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink)
            .when_some(key, |el, k| el.child(icon(k, Size::Sm)))
            .child(label.into())
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.6)))
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// 32px tracked primary button; `busy` leads with a spinner and drops the click.
pub fn primary_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    busy: bool,
    on: Click,
    cx: &App,
) -> ButtonFrame {
    let t = tokens(cx);
    let id = id.into();
    let inert = disabled || busy;
    tracked(
        id.clone(),
        ButtonFrame::slanted(ElementId::Name(id), 32.0, inert, cx)
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(zpx(8.0))
            .typed(Type::Body)
            .font_weight(FontWeight::MEDIUM)
            .when(busy, |el| el.child(spinner(Size::Sm, faded_ink(&t))))
            .child(label.into())
            .when(!inert, |el| {
                el.on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

pub fn square_primary_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    busy: bool,
    on: Click,
    cx: &App,
) -> ButtonFrame {
    let t = tokens(cx);
    let id = id.into();
    let inert = disabled || busy;
    tracked(
        id.clone(),
        ButtonFrame::square(ElementId::Name(id))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(zpx(8.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.accent)
            .bg(t.accent)
            .typed(Type::Body)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.accent_ink)
            .when(busy, |el| el.child(icon(Key::Loading, Size::Sm)))
            .child(label.into())
            .map(|el| {
                if inert {
                    el.opacity(0.5)
                } else {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.accent_hover))
                        .on_click(move |_, window, cx| on(window, cx))
                }
            }),
    )
}

/// Shrinks a 32px tracked button to `Button size="sm"` (`h-6 px-2 gap-1.5 text-ui font-medium`).
pub fn small_button<E: Styled>(button: E) -> E {
    button
        .h(zpx(24.0))
        .px(zpx(8.0))
        .gap(zpx(6.0))
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
}

/// Tracked square icon button at a given `side` (e.g. 24px inline or 32px chrome) and icon `size`.
pub fn square_icon_button(
    id: impl Into<SharedString>,
    key: Key,
    side: f32,
    size: Size,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .size(zpx(side))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .text_color(t.ink_dim)
            .child(icon(key, size))
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// Tracked 24px inline icon button (`settings/ui.rs` `icon_button`).
pub fn inline_icon_button(
    id: impl Into<SharedString>,
    key: Key,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    square_icon_button(id, key, 24.0, Size::Sm, disabled, on, cx)
}

/// Tracked 24px inline icon button supporting `danger` hover and `OnClick` (`hosts/widgets.rs`).
pub fn row_icon_button(
    id: impl Into<SharedString>,
    key: Key,
    danger: bool,
    enabled: bool,
    on_click: OnClick,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let id: SharedString = id.into();
    let el = div()
        .id(ElementId::Name(id.clone()))
        .relative()
        .size(zpx(24.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(3.0))
        .text_color(if danger { t.bad_ink } else { t.ink_dim })
        .child(icon(key, Size::Sm))
        .when(!enabled, |el| el.opacity(0.5))
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(move |s| {
                    if danger {
                        s.bg(t.bad.opacity(0.1))
                    } else {
                        s.bg(t.edge.opacity(0.6)).text_color(t.ink)
                    }
                })
                .on_click(on_click)
        });
    tracked(id, el).into_any_element()
}

/// Untracked 24px icon button (`rounded(3)`, `panel_2` hover, optional active state); caller adds
/// glyph or `on_click`.
pub fn small_icon_button(
    id: impl Into<SharedString>,
    active: bool,
    ground: Ground,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let fill = t.fill(ground);
    div()
        .id(id.into())
        .relative()
        .size(zpx(24.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(3.0))
        .cursor_pointer()
        .map(|el| {
            if active {
                el.bg(fill).text_color(t.ink)
            } else {
                el.text_color(t.ink_dim)
                    .hover(move |s| s.bg(fill).text_color(t.ink))
            }
        })
}

/// `Button` builder (`hosts/widgets.rs` & `navigation/toast.rs`): md is 30px, sm 24px.
pub struct ActionButton {
    id: SharedString,
    label: SharedString,
    look: Look,
    small: bool,
    enabled: bool,
    busy: bool,
    square: bool,
}

impl ActionButton {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, look: Look) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            look,
            small: false,
            enabled: true,
            busy: false,
            square: false,
        }
    }

    pub fn small(mut self, small: bool) -> Self {
        self.small = small;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn square(mut self) -> Self {
        self.square = true;
        self
    }

    pub fn render(self, on_click: Option<OnClick>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let Self {
            id,
            label,
            look,
            small,
            enabled,
            busy,
            square,
        } = self;
        let live = enabled && !busy;
        if look == Look::Primary && !square {
            let default_h = if small { 24.0 } else { 30.0 };
            let base = ButtonFrame::slanted(ElementId::Name(id.clone()), default_h, !live, cx)
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .font_weight(FontWeight::MEDIUM)
                .when(small, |el| {
                    el.h(zpx(24.0)).px(zpx(8.0)).gap(zpx(6.0)).typed(Type::Ui)
                })
                .when(!small, |el| {
                    el.h(zpx(30.0))
                        .px(zpx(12.0))
                        .gap(zpx(8.0))
                        .typed(Type::Body)
                })
                .when(busy, |el| el.child(spinner(Size::Xs, faded_ink(&t))))
                .child(label);
            let styled = match on_click.filter(|_| live) {
                Some(f) => base.on_click(f),
                None => base,
            };
            return tracked(id, styled).into_any_element();
        }
        let base = ButtonFrame::square(ElementId::Name(id.clone()))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .rounded(zpx(3.0))
            .border_1()
            .font_weight(FontWeight::MEDIUM)
            .when(small, |el| {
                el.h(zpx(24.0)).px(zpx(8.0)).gap(zpx(6.0)).typed(Type::Ui)
            })
            .when(!small, |el| {
                el.h(zpx(30.0))
                    .px(zpx(12.0))
                    .gap(zpx(8.0))
                    .typed(Type::Body)
            })
            .when(!live && look != Look::Primary, |el| el.opacity(0.5))
            .when(busy, |el| el.child(spinner(Size::Xs, t.ink_dim)))
            .child(label);
        let styled = match look {
            Look::Primary => base
                .border_color(t.accent)
                .bg(t.accent)
                .text_color(t.accent_ink)
                .when(live, |el| el.hover(move |s| s.bg(t.accent_hover)))
                .when(!live, |el| {
                    el.bg(t.accent.opacity(0.5))
                        .border_color(gpui::transparent_black())
                        .text_color(faded_ink(&t))
                }),
            Look::Ghost => base
                .border_color(t.edge)
                .bg(t.panel_2)
                .text_color(t.ink)
                .when(live, |el| el.hover(move |s| s.bg(t.edge.opacity(0.6)))),
            Look::Danger => base
                .border_color(t.bad.opacity(0.25))
                .text_color(t.bad_ink)
                .when(live, |el| el.hover(move |s| s.bg(t.bad.opacity(0.1)))),
        };
        let styled = match on_click.filter(|_| live) {
            Some(f) => styled.cursor_pointer().on_click(f),
            None => styled,
        };
        tracked(id, styled).into_any_element()
    }
}

/// `Button` builder with optional leading glyph (`workshop/chrome.rs` `Btn`).
pub struct Btn {
    pub id: SharedString,
    pub label: SharedString,
    pub look: Look,
    pub small: bool,
    pub busy: bool,
    pub disabled: bool,
    pub glyph: Option<Key>,
    pub square: bool,
}

impl Btn {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            look: Look::Ghost,
            small: false,
            busy: false,
            disabled: false,
            glyph: None,
            square: false,
        }
    }

    pub fn icon(mut self, glyph: Key) -> Self {
        self.glyph = Some(glyph);
        self
    }

    pub fn primary(mut self) -> Self {
        self.look = Look::Primary;
        self
    }

    pub fn danger(mut self) -> Self {
        self.look = Look::Danger;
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

    pub fn square(mut self) -> Self {
        self.square = true;
        self
    }

    pub fn render(
        self,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> ButtonFrame {
        let t = tokens(cx);
        let inert = self.busy || self.disabled;
        let glyph_size = if self.small { Size::Xs } else { Size::Sm };
        if self.look == Look::Primary && !self.square {
            let default_h = if self.small { 24.0 } else { 32.0 };
            let el = ButtonFrame::slanted(ElementId::Name(self.id.clone()), default_h, inert, cx)
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .font_weight(FontWeight::MEDIUM)
                .map(|el| {
                    if self.small {
                        el.h(zpx(24.0)).gap(zpx(6.0)).px(zpx(8.0)).typed(Type::Ui)
                    } else {
                        el.gap(zpx(8.0))
                            .px(zpx(12.0))
                            .py(zpx(7.0))
                            .typed(Type::Body)
                    }
                })
                .when(!inert, |el| el.on_click(on_click))
                .when(self.busy, |el| el.child(spinner(glyph_size, faded_ink(&t))))
                .children(
                    (!self.busy)
                        .then_some(self.glyph)
                        .flatten()
                        .map(|g| icon(g, glyph_size)),
                )
                .child(self.label);
            return tracked(self.id, el);
        }
        let el = ButtonFrame::square(ElementId::Name(self.id.clone()))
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
            .map(|el| match self.look {
                Look::Primary => el
                    .border_color(t.accent)
                    .bg(t.accent)
                    .text_color(t.accent_ink)
                    .when(!inert, |el| el.hover(move |s| s.bg(t.accent_hover))),
                Look::Ghost => el
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .text_color(t.ink)
                    .when(!inert, |el| el.hover(move |s| s.bg(t.edge.opacity(0.6)))),
                Look::Danger => el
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
