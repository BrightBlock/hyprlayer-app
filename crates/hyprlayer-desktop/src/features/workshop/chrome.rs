//! `components/workshop.tsx`'s rows and frame, shared by the agent, skill and prompt libraries.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, Div, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};

pub const NAV_WIDTH: f32 = 220.0;
/// `uiStore`'s `WORKSHOP_LIST_WIDTH`; dragging it (260 to 480) isn't ported.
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
        .gap(px(8.0))
        .rounded(px(6.0))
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
        .px(px(10.0))
        .py(px(6.0))
        .typed(Type::Body)
        .children(dot.map(|c| div().flex_none().size(px(6.0)).rounded_full().bg(c)))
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
        .gap(px(8.0))
        .px(px(6.0))
        .pb(px(4.0))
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
        .h(px(36.0))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.0))
        .border_b_1()
        .border_color(t.edge)
        .pl(px(16.0))
        .pr(px(12.0))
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
                .gap(px(2.0))
                .child(a)
        }))
}

/// `ListCardRow`'s parts; `title` is the only one every row has.
#[derive(Default)]
pub struct Card {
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
    card: Card,
    selected: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    bordered_row(id, selected, cx)
        .items_start()
        .px(px(10.0))
        .py(px(8.0))
        .children(
            card.leading
                .map(|l| div().h(px(20.0)).flex_none().flex().items_center().child(l)),
        )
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
                        .gap_x(px(6.0))
                        .gap_y(px(4.0))
                        .child(
                            div()
                                .min_w_0()
                                .max_w_full()
                                .truncate()
                                .typed(Type::Body)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(t.ink)
                                .child(card.title),
                        )
                        .children(card.badges.map(|b| {
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.0))
                                .child(b)
                        })),
                )
                .children(card.description.map(|d| {
                    div()
                        .mt(px(2.0))
                        .line_clamp(1)
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(d)
                }))
                .children(card.meta.map(|m| {
                    div()
                        .mt(px(2.0))
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(m)
                })),
        )
        .children(card.trailing.map(|tr| {
            div()
                .flex_none()
                .pt(px(2.0))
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
                .w(px(LIST_WIDTH))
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
                .flex_1()
                .min_w_0()
                .overflow_y_scroll()
                .child(detail),
        )
}
