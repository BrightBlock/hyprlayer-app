//! The webview primitives these screens use (`ui.tsx`'s Button, Badge, ErrorNote, Dialog and
//! `SettingsCard`), as the hosts feature draws them.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, ClickEvent, Div, ElementId, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window,
};
use gpui::{Entity, HighlightStyle, StyledText};
use gpui_component::spinner::Spinner;
use gpui_component::FocusableExt as _;
use gpui_component::Sizable as _;
use hyprlayer_ui::button::faded_primary;
use hyprlayer_ui::dialog::Size;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::input::{Input, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Ghost,
    Primary,
    Danger,
}

pub type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// `Button`: md is 30px, sm 24px. A disabled or busy one takes no click.
pub struct Button {
    id: SharedString,
    label: SharedString,
    variant: Variant,
    small: bool,
    enabled: bool,
    busy: bool,
}

impl Button {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        variant: Variant,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            variant,
            small: false,
            enabled: true,
            busy: false,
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

    pub fn render(self, on_click: Option<OnClick>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let Self {
            id,
            label,
            variant,
            small,
            enabled,
            busy,
        } = self;
        let live = enabled && !busy;
        let base = div()
            .id(ElementId::Name(id.clone()))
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
            .when(!live && variant != Variant::Primary, |el| el.opacity(0.5))
            .when(busy, |el| {
                el.child(Spinner::new().xsmall().color(t.ink_dim))
            })
            .child(label);
        let styled = match variant {
            Variant::Primary => base
                .border_color(t.accent)
                .bg(t.accent)
                .text_color(t.accent_ink)
                .when(live, |el| el.hover(move |s| s.bg(t.accent_hover)))
                .when(!live, |el| faded_primary(el, cx)),
            Variant::Ghost => base
                .border_color(t.edge)
                .bg(t.panel_2)
                .text_color(t.ink)
                .when(live, |el| el.hover(move |s| s.bg(t.edge.opacity(0.6)))),
            Variant::Danger => base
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

/// A 24px icon button: `RowIcon` and the list's `ROW_BUTTON`.
pub fn icon_button(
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
        .child(icon(key, IconSize::Sm))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
}

pub fn badge(tone: Tone, label: impl Into<SharedString>, cx: &App) -> Div {
    let t = tokens(cx);
    let (bg, fg) = match tone {
        Tone::Ok => (t.ok.opacity(0.15), t.ok),
        Tone::Warn => (t.warn.opacity(0.15), t.warn_ink),
        Tone::Bad => (t.bad.opacity(0.15), t.bad),
    };
    div()
        .flex_none()
        .px(zpx(6.0))
        .py(zpx(2.0))
        .rounded(zpx(3.0))
        .bg(bg)
        .text_color(fg)
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

pub fn spinner(cx: &App) -> Spinner {
    Spinner::new().xsmall().color(tokens(cx).ink_dim)
}

/// `WorkStatus`: a spinner and the step, with an ellipsis.
pub fn work_status(label: &str, cx: &App) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(6.0))
        .child(spinner(cx))
        .child(
            div()
                .typed(Type::Ui)
                .text_color(tokens(cx).ink_dim)
                .child(format!("{label}…")),
        )
}

pub fn dot(color: Hsla, size: f32) -> Div {
    div().flex_none().size(zpx(size)).rounded_full().bg(color)
}

/// `ErrorNote`.
pub fn error_note(id: &str, error: &UiError, cx: &App) -> AnyElement {
    let t = tokens(cx);
    tracked(
        SharedString::from(id.to_string()),
        div()
            .relative()
            .p(zpx(12.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.bad.opacity(0.3))
            .bg(t.bad.opacity(0.1))
            .typed(Type::Body)
            .child(div().text_color(t.bad).child(error.message.clone()))
            .children(
                error
                    .remedy
                    .clone()
                    .map(|r| div().mt(zpx(4.0)).text_color(t.ink_dim).child(r)),
            ),
    )
    .into_any_element()
}

/// `Remedy`: a backticked command reads as code, to paste into a terminal.
pub fn remedy(text: &str, cx: &App) -> Div {
    let t = tokens(cx);
    // Odd parts sat between backticks.
    let parts = text
        .split('`')
        .enumerate()
        .filter(|(_, part)| !part.is_empty())
        .map(|(i, part)| match i % 2 {
            1 => div()
                .typed(Type::Meta)
                .text_color(t.ink)
                .child(part.to_string()),
            _ => div().child(part.to_string()),
        });
    div()
        .flex()
        .flex_wrap()
        .typed(Type::Body)
        .text_color(t.ink_dim)
        .children(parts)
}

pub fn label(text: &str, cx: &App) -> Div {
    div()
        .typed(Type::Label)
        .text_color(tokens(cx).ink_dim)
        .child(text.to_uppercase())
}

/// `SettingsCard`; `flush` hands the body to rows with their own padding.
pub fn card(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .w_full()
        .flex()
        .flex_col()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
}

pub struct Modal {
    pub id: &'static str,
    pub size: Size,
    pub top: bool,
    pub seams: bool,
    pub title: Option<AnyElement>,
    /// Escape and the backdrop call it; `closable` also shows the close button.
    pub on_close: Option<OnClick>,
    pub closable: bool,
    pub body: AnyElement,
    pub footer: Option<AnyElement>,
}

/// `Dialog`: a backdrop and a panel, drawn above the shell. Input below it is occluded.
pub fn modal(m: Modal, window: &Window, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let header = m.title.is_some() || m.closable;
    let close = m.on_close.map(std::rc::Rc::new);
    let header_row = header.then(|| {
        let button = close.clone().filter(|_| m.closable).map(|close| {
            icon_button(
                format!("{}-close", m.id),
                Key::Close,
                false,
                true,
                Box::new(move |e, w, cx| close(e, w, cx)),
                cx,
            )
        });
        div()
            .flex_none()
            .flex()
            .items_start()
            .justify_between()
            .gap(zpx(8.0))
            .px(zpx(16.0))
            .py(zpx(12.0))
            .when(m.seams, |el| el.border_b_1().border_color(t.edge))
            .child(
                div()
                    .min_w_0()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .children(m.title),
            )
            .children(button)
    });
    let panel = div()
        .id(SharedString::from(format!("{}-panel", m.id)))
        .relative()
        .w_full()
        .max_w(m.size.width())
        .max_h_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .shadow_2xl()
        .on_click(|_, _, cx| cx.stop_propagation())
        .children(header_row)
        .child(
            div()
                .id(SharedString::from(format!("{}-body", m.id)))
                .min_h_0()
                .flex_1()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .p(zpx(16.0))
                .child(m.body),
        )
        .children(m.footer.map(|f| {
            div()
                .flex_none()
                .px(zpx(16.0))
                .py(zpx(12.0))
                .when(m.seams, |el| el.border_t_1().border_color(t.edge))
                .child(f)
        }));
    let top = window.viewport_size().height * 0.06;
    let backdrop = close;
    tracked(
        m.id,
        div()
            .id(m.id)
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .p(zpx(16.0))
            .bg(t.surface.opacity(0.7))
            .when(m.top, |el| el.items_start().pt(top))
            .when(!m.top, |el| el.items_center())
            .when_some(backdrop, |el, close| {
                el.on_click(move |e, w, cx| close(e, w, cx))
            })
            .child(panel),
    )
    .into_any_element()
}

/// One paragraph whose `(text, strong)` parts flow inline; strong parts take `strong`.
pub fn rich(token: Type, base: Hsla, strong: Hsla, parts: &[(&str, bool)]) -> Div {
    let text: String = parts.iter().map(|(part, _)| *part).collect();
    let highlights: Vec<_> = parts
        .iter()
        .scan(0, |start, (part, is_strong)| {
            let range = *start..*start + part.len();
            *start = range.end;
            Some((range, *is_strong))
        })
        .filter(|(_, is_strong)| *is_strong)
        .map(|(range, _)| {
            let style = HighlightStyle {
                color: Some(strong),
                ..Default::default()
            };
            (range, style)
        })
        .collect();
    div()
        .typed(token)
        .text_color(base)
        .child(StyledText::new(text).with_highlights(highlights))
}

/// `TextInput`: a destination field is monospace, and a refused value has a red border.
pub fn field(input: &Entity<InputState>, mono: bool, invalid: bool, cx: &App) -> Input {
    let t = tokens(cx);
    Input::new(input)
        .when(mono, |field| field.font_family(fonts::mono().family))
        .when(invalid, |field| {
            field.border_color(t.bad.opacity(0.6)).focus_ring(false)
        })
}

pub fn text(token: Type, color: Hsla, body: impl Into<SharedString>) -> Div {
    div().typed(token).text_color(color).child(body.into())
}
