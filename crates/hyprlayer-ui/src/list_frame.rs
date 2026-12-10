//! Master-detail library chrome: bordered rows, nav filters, list headers, list card rows,
//! strip tabs, and split list/detail frame.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    canvas, div, AnyElement, App, Div, ElementId, FontWeight, Global, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window,
};

use crate::scale::zpx;
use crate::theme::tokens;
use crate::track::tracked;
use crate::type_scale::{Type, Typed as _};

pub const NAV_WIDTH: f32 = 220.0;
/// The app rail left of the page.
const RAIL_WIDTH: f32 = 48.0;
/// `uiStore`'s `WORKSHOP_LIST_WIDTH`.
pub const LIST_WIDTH: f32 = 330.0;

/// `BORDERED_ROW` with `ROW_SELECTED` or `ROW_IDLE`; the caller adds padding and `on_click`.
pub fn bordered_row(id: impl Into<ElementId>, selected: bool, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    div()
        .id(id)
        .relative()
        .w_full()
        .flex()
        .items_center()
        .gap(zpx(8.0))
        .rounded(zpx(6.0))
        .border_1()
        .cursor_pointer()
        .text_color(t.ink)
        .map(|el| {
            if selected {
                el.border_color(t.accent.opacity(0.3))
                    .bg(t.accent.opacity(0.1))
            } else {
                el.border_color(gpui::transparent_black())
                    .hover(move |s| s.bg(t.edge.opacity(0.4)))
            }
        })
}

fn count(n: usize, cx: &App) -> Div {
    div()
        .flex_none()
        .typed(Type::Ui)
        .text_color(tokens(cx).ink_dim)
        .opacity(0.7)
        .child(n.to_string())
}

/// `NavFilterRow`.
pub fn nav_filter_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    n: Option<usize>,
    dot: Option<Hsla>,
    selected: bool,
    cx: &App,
) -> Stateful<Div> {
    bordered_row(id, selected, cx)
        .px(zpx(10.0))
        .py(zpx(6.0))
        .typed(Type::Body)
        .children(dot.map(|c| div().flex_none().size(zpx(6.0)).rounded_full().bg(c)))
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .children(n.map(|n| count(n, cx)))
}

/// `NavGroupLabel`.
pub fn nav_group_label(
    label: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    cx: &App,
) -> Div {
    let label: SharedString = label.into();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(zpx(8.0))
        .px(zpx(6.0))
        .pb(zpx(4.0))
        .child(
            div()
                .min_w_0()
                .truncate()
                .typed(Type::Label)
                .text_color(tokens(cx).ink_dim)
                .child(label.to_uppercase()),
        )
        .children(trailing)
}

/// `ListHeader`.
pub fn list_header(text: impl Into<SharedString>, actions: Option<AnyElement>, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .h(zpx(36.0))
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(8.0))
        .border_b_1()
        .border_color(t.edge)
        .pl(zpx(16.0))
        .pr(zpx(12.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(text.into()),
        )
        .children(actions.map(|a| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(zpx(2.0))
                .child(a)
        }))
}

/// `ListCardRow`'s parts; `title` is the only one every row has.
#[derive(Default)]
pub struct ListCard {
    pub title: SharedString,
    pub badges: Option<AnyElement>,
    pub description: Option<SharedString>,
    pub meta: Option<AnyElement>,
    pub leading: Option<AnyElement>,
    pub trailing: Option<AnyElement>,
}

/// `ListCardRow`.
pub fn list_card_row(
    id: impl Into<ElementId>,
    card: ListCard,
    selected: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    bordered_row(id, selected, cx)
        .items_start()
        .px(zpx(10.0))
        .py(zpx(8.0))
        .children(card.leading.map(|l| {
            div()
                .h(zpx(20.0))
                .flex_none()
                .flex()
                .items_center()
                .child(l)
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x(zpx(6.0))
                        .gap_y(zpx(4.0))
                        .child(
                            div()
                                .min_w_0()
                                .max_w_full()
                                .truncate()
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink)
                                .child(card.title),
                        )
                        .children(card.badges.map(|b| {
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(zpx(4.0))
                                .child(b)
                        })),
                )
                .children(card.description.map(|d| {
                    div()
                        .mt(zpx(2.0))
                        .line_clamp(1)
                        .text_ellipsis()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(d)
                }))
                .children(card.meta.map(|m| {
                    div()
                        .mt(zpx(2.0))
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(m)
                })),
        )
        .children(card.trailing.map(|tr| {
            div()
                .flex_none()
                .pt(zpx(2.0))
                .text_right()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(tr)
        }))
}

/// `WorkshopFrame`'s list and detail columns, right of the page's nav.
pub fn frame(list: impl IntoElement, detail: impl IntoElement, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .size_full()
        .min_h_0()
        .flex()
        .child(
            div()
                .w(zpx(LIST_WIDTH))
                .flex_none()
                .min_h_0()
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(t.edge)
                .child(list),
        )
        .child(
            div()
                .id("workshop-detail")
                .relative()
                .flex_1()
                .min_w_0()
                .overflow_y_scroll()
                .child(detail)
                .child(
                    canvas(
                        |bounds, window, cx| {
                            let width = f32::from(bounds.size.width).round();
                            let slot = &mut cx.default_global::<DetailWidth>().0;
                            if slot.is_none_or(|prev| (prev - width).abs() >= 1.0) {
                                *slot = Some(width);
                                window.refresh();
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
}

/// The detail column's width in the last frame: container queries read it.
#[derive(Default)]
struct DetailWidth(Option<f32>);

impl Global for DetailWidth {}

/// Whether the detail column's content box at `px-7` is at least `width`.
pub fn editor_at_least(width: f32, cx: &App) -> bool {
    cx.try_global::<DetailWidth>()
        .and_then(|w| w.0)
        .is_none_or(|w| w - 56.0 >= width)
}

pub fn detail_width(window: &Window, cx: &App) -> f32 {
    cx.try_global::<DetailWidth>()
        .and_then(|w| w.0)
        .unwrap_or_else(|| {
            f32::from(window.viewport_size().width) - RAIL_WIDTH - NAV_WIDTH - LIST_WIDTH
        })
}

/// One `TabStrip` tab; the caller adds `on_click`.
pub fn strip_tab(
    id: impl Into<SharedString>,
    label: impl IntoElement,
    on: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id: SharedString = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .rounded(zpx(6.0))
            .px(zpx(8.0))
            .py(zpx(4.0))
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .map(|el| {
                if on {
                    el.bg(t.panel_2).text_color(t.ink)
                } else {
                    el.text_color(t.ink_dim).hover(move |s| s.text_color(t.ink))
                }
            })
            .child(label),
    )
}
