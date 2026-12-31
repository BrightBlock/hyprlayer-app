//! Segmented controls: `bordered` toolbar toggle, default `panel_2` pill picker, and `compact`
//! bordered picker used in plan/goal views.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ClickEvent, Div, ElementId, FontWeight, InteractiveElement as _, MouseButton,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window, div,
};

use crate::scale::zpx;
use crate::theme::{Ground, tokens};
use crate::track::tracked;
use crate::type_scale::{Type, Typed as _};

pub type Pick = Rc<dyn Fn(&str, &mut Window, &mut App)>;

pub fn pick(f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Pick {
    Rc::new(f)
}

pub type SegmentClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// One option of a `bordered` row; the caller adds its label and `on_click`.
pub fn segment(id: impl Into<SharedString>, on: bool, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    div()
        .id(id.into())
        .relative()
        .h(zpx(20.0))
        // `px-2` less the border that stands in for `ring-inset`, so the pick doesn't widen.
        .px(zpx(7.0))
        .flex()
        .items_center()
        .rounded(zpx(2.0))
        .border_1()
        .border_color(gpui::transparent_black())
        .typed(Type::Ui)
        .cursor_pointer()
        .tab_index(0)
        .focus_visible(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .map(|el| match on {
            true => el
                .bg(t.accent_soft)
                .border_color(t.edge)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink),
            false => el
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink_dim)
                .hover(move |s| s.text_color(t.ink)),
        })
}

pub fn bordered(ground: Ground, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(2.0))
        .p(zpx(2.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.fill(ground))
}

/// `SegmentedControl`'s default variant: one tracked `id:value` per option.
pub fn segmented(
    id: &str,
    options: &[(&str, &str)],
    value: &str,
    on: Pick,
    ground: Ground,
    cx: &App,
) -> Div {
    let options: Vec<(&str, &str, bool)> = options.iter().map(|(v, l)| (*v, *l, false)).collect();
    segmented_with(id, &options, value, on, ground, cx)
}

/// `segmented` whose `(value, label, disabled)` options may be disabled: dimmed and deaf to clicks.
pub fn segmented_with(
    id: &str,
    options: &[(&str, &str, bool)],
    value: &str,
    on: Pick,
    ground: Ground,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .p(zpx(2.0))
        .rounded(zpx(3.0))
        .bg(t.fill(ground))
        .children(options.iter().map(|(v, label, disabled)| {
            let selected = *v == value;
            let (on, v) = (on.clone(), v.to_string());
            let key: SharedString = format!("{id}:{v}").into();
            tracked(
                key.clone(),
                div()
                    .id(ElementId::Name(key))
                    .relative()
                    .px(zpx(10.0))
                    .py(zpx(2.0))
                    .rounded(zpx(2.0))
                    .typed(Type::Ui)
                    .when(selected, |el| {
                        el.bg(t.panel)
                            .shadow_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                    })
                    .when(!selected, |el| el.text_color(t.ink_2))
                    .child(label.to_string())
                    .map(|el| match disabled {
                        true => el.opacity(0.5),
                        false => el
                            .cursor_pointer()
                            .tab_index(0)
                            .focus_visible(move |s| s.bg(t.accent_soft))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .when(!selected, |el| el.hover(move |s| s.text_color(t.ink)))
                            .on_click(move |_, window, cx| on(&v, window, cx)),
                    }),
            )
        }))
}

/// One `pill_row` option; a disabled one takes no click.
pub struct Segment {
    pub id: SharedString,
    pub label: SharedString,
    pub on: bool,
    pub disabled: bool,
    pub on_click: Option<SegmentClick>,
}

/// Default `panel_2` segmented control from explicit `Segment`s; `fill` stretches options equally.
pub fn pill_row(segments: Vec<Segment>, fill: bool, ground: Ground, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .when(!fill, |el| el.flex_none())
        .rounded(zpx(3.0))
        .bg(t.fill(ground))
        .p(zpx(2.0))
        .children(segments.into_iter().map(move |s| {
            let el = div()
                .id(ElementId::Name(s.id.clone()))
                .relative()
                .when(fill, |el| el.flex_1())
                .flex()
                .justify_center()
                .rounded(zpx(2.0))
                .px(zpx(10.0))
                .py(zpx(2.0))
                .typed(Type::Ui)
                .map(|el| {
                    if s.on {
                        el.bg(t.panel)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .shadow_sm()
                    } else {
                        el.text_color(t.ink_2)
                    }
                })
                .when(s.disabled, |el| el.opacity(0.5))
                .map(|el| match (s.disabled, s.on_click) {
                    (false, Some(on_click)) => el
                        .cursor_pointer()
                        .tab_index(0)
                        .focus_visible(move |st| st.bg(t.accent_soft))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .hover(move |st| st.text_color(t.ink))
                        .on_click(on_click),
                    _ => el,
                })
                .child(s.label);
            tracked(s.id, el)
        }))
}

/// One option of a `compact` bordered segmented picker; the caller adds `on_click`.
pub fn compact_segment(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    ground: Ground,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .h(zpx(24.0))
            .px(zpx(8.0))
            .flex()
            .items_center()
            .rounded(zpx(3.0))
            .cursor_pointer()
            .typed(Type::Ui)
            .text_color(if on { t.ink } else { t.ink_dim })
            .when(on, |el| el.bg(t.fill(ground)))
            .hover(move |s| s.text_color(t.ink))
            .child(label.into()),
    )
}

/// Compact bordered segmented picker (`rounded-[5px] border border-edge p-[2px]`).
pub fn compact(segments: impl IntoIterator<Item = Stateful<Div>>, cx: &App) -> Div {
    div()
        .flex()
        .flex_none()
        .gap(zpx(2.0))
        .p(zpx(2.0))
        .rounded(zpx(5.0))
        .border_1()
        .border_color(tokens(cx).edge)
        .children(segments)
}
