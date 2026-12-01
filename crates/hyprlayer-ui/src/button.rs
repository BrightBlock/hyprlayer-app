//! Buttons recede into their surface (bordered, panel-2 on hover); only a committing action is
//! filled, and a destructive one is red (ADR-0006 "Icon buttons", the subtle-chrome rule).

use crate::scale::zpx;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Div, ElementId, FontWeight, InteractiveElement, ParentElement, SharedString,
    Stateful, Styled,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::Disableable as _;

use crate::icon::{icon, Key, Size};
use crate::theme::tokens;
use crate::type_scale::{Type, Typed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Subtle,
    /// `Button`'s default `ghost`: bordered on panel-2.
    Ghost,
    Primary,
    Danger,
}

/// A positioned 28px button labelled like `Button size="sm"`; the caller adds `on_click`.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: Variant,
    cx: &App,
) -> Stateful<Div> {
    frame(id, variant, cx).child(label.into())
}

/// `button` with a leading icon, as `<Button><Icon size="sm" />label</Button>`.
pub fn with_icon(
    id: impl Into<ElementId>,
    key: Key,
    label: impl Into<SharedString>,
    variant: Variant,
    cx: &App,
) -> Stateful<Div> {
    frame(id, variant, cx)
        .child(icon(key, Size::Sm))
        .child(label.into())
}

fn frame(id: impl Into<ElementId>, variant: Variant, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    let base = div()
        .id(id)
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
            .hover(move |s| s.bg(t.panel_2)),
        Variant::Ghost => base
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .text_color(t.ink)
            .hover(move |s| s.bg(t.edge.opacity(0.6))),
        Variant::Primary => base
            .bg(t.accent)
            .text_color(t.accent_ink)
            .hover(move |s| s.bg(t.accent_hover)),
        Variant::Danger => base
            .bg(t.bad)
            .text_color(gpui::white())
            .hover(move |s| s.opacity(0.9)),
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
) -> Stateful<Div> {
    let t = tokens(cx);
    let sized = match scale {
        Scale::Md => div()
            .px(zpx(12.0))
            .py(zpx(6.0))
            .gap(zpx(8.0))
            .typed(Type::Body),
        Scale::Sm => div()
            .h(zpx(24.0))
            .px(zpx(8.0))
            .gap(zpx(6.0))
            .typed(Type::Ui),
    };
    let base = sized
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .rounded(zpx(3.0))
        .border_1()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(label.into());
    match look {
        Look::Primary => base
            .border_color(t.accent)
            .bg(t.accent)
            .text_color(t.accent_ink)
            .hover(move |s| s.bg(t.accent_hover)),
        Look::Ghost => base
            .border_color(t.edge)
            .bg(t.panel_2)
            .text_color(t.ink)
            .hover(move |s| s.bg(t.edge.opacity(0.6))),
        Look::Danger => base
            .border_color(t.bad.opacity(0.25))
            .text_color(t.bad_ink)
            .hover(move |s| s.bg(t.bad.opacity(0.1))),
    }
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
pub fn sm(button: Stateful<Div>) -> Stateful<Div> {
    button.h(zpx(24.0)).px(zpx(8.0))
}

/// Primary styling for `gpui_component::button::Button` that keeps Tauri's `bg-accent
/// text-accent-ink` disabled look (`opacity-50`) instead of gpui-component's `muted_foreground`.
pub fn primary(button: Button, disabled: bool, cx: &App) -> Button {
    let button = button.primary().disabled(disabled);
    if !disabled {
        return button;
    }
    let t = tokens(cx);
    button.bg(t.accent).text_color(t.accent_ink).opacity(0.5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        px, size, AppContext as _, Context, IntoElement, Render, TestAppContext, VisualTestContext,
        Window,
    };
    use gpui_component::Root;

    struct DisabledButtonView;

    impl Render for DisabledButtonView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(primary(
                Button::new("disabled-primary").label("Submit"),
                true,
                cx,
            ))
        }
    }

    #[gpui::test]
    fn disabled_primary_button_uses_accent_and_dark_ink(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let _ = crate::fonts::register(cx);
            gpui_component::init(cx);
            crate::theme::install(crate::theme::Mode::Dark, crate::theme::Tokens::dark(), cx);
        });
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|_| DisabledButtonView);
            Root::new(view, window, cx)
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.simulate_resize(size(px(300.), px(120.)));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let t = tokens(cx);
            let theme = gpui_component::Theme::global(cx);
            assert_eq!(theme.button_primary, t.accent);
            assert_eq!(theme.button_primary_foreground, t.accent_ink);
            let quads = window.painted_quads();
            let has_accent = quads.iter().any(|q| {
                q.background == gpui::Background::from(t.accent)
                    || q.background == gpui::Background::from(t.accent.opacity(0.5))
            });
            assert!(
                has_accent,
                "disabled primary button must paint Tauri accent background, not muted 15%"
            );
        });
    }
}
