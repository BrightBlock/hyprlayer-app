//! `components/workshop.tsx`'s rows and frame, and the `components/ui.tsx` controls the agent,
//! skill and prompt libraries share.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, canvas, deferred, div, AnyElement, App, ClickEvent, Div, ElementId, Entity,
    FontWeight, Global, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, TextRun,
    Window,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;

pub const NAV_WIDTH: f32 = 220.0;
/// The app rail left of the page.
const RAIL_WIDTH: f32 = 48.0;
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
                                .font_weight(gpui::FontWeight::MEDIUM)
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
                            let width = f32::from(bounds.size.width);
                            if cx.default_global::<DetailWidth>().0.replace(width) != Some(width) {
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

/// The detail column's width in the last frame: the webview's container queries read it.
#[derive(Default)]
struct DetailWidth(Option<f32>);

impl Global for DetailWidth {}

/// The agent editor's `@container` at `px-7`: whether its content box is at least `width`.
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

/// `TextInput`: `text-body` on `panel-2` inside an `edge` border, 3px round.
pub fn text_input(state: &Entity<InputState>, cx: &App) -> Input {
    let t = tokens(cx);
    Input::new(state)
        .typed(Type::Body)
        .bg(t.panel_2)
        .border_color(t.edge)
        .rounded(zpx(3.0))
}

/// A `<textarea>` on `panel-2` in `token`. It pads 10×8 inside; a caller adds what its `p-*` needs beyond that.
pub fn text_area(state: &Entity<TextareaState>, token: Type, cx: &App) -> Textarea {
    let t = tokens(cx);
    Textarea::new(state)
        .typed(token)
        .bg(t.panel_2)
        .border_color(t.edge)
}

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

/// `BadgeTone`; `callout` reads Warn and Bad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
    Dim,
    Accent,
}

/// `Badge`.
pub fn badge(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let t = tokens(cx);
    let el = div()
        .flex_none()
        .flex()
        .items_center()
        .rounded(zpx(3.0))
        .px(zpx(6.0))
        .py(zpx(2.0))
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM);
    match tone {
        Tone::Ok => el.bg(t.ok.opacity(0.15)).text_color(t.ok),
        Tone::Warn => el.bg(t.warn.opacity(0.15)).text_color(t.warn_ink),
        Tone::Bad => el.bg(t.bad.opacity(0.15)).text_color(t.bad),
        Tone::Dim => el.bg(t.edge.opacity(0.6)).text_color(t.ink_dim),
        Tone::Accent => el
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .text_color(t.ink),
    }
    .child(label.into())
}

/// `Callout` in its warn or bad tone.
pub fn callout(tone: Tone, glyph: Key, body: impl IntoElement, cx: &App) -> Div {
    let t = tokens(cx);
    let (edge, bg, ink) = match tone {
        Tone::Bad => (t.bad.opacity(0.35), t.bad.opacity(0.1), t.bad),
        _ => (t.warn.opacity(0.35), t.warn.opacity(0.1), t.warn_ink),
    };
    div()
        .flex()
        .gap(zpx(10.0))
        .rounded(zpx(8.0))
        .border_1()
        .border_color(edge)
        .bg(bg)
        .p(zpx(12.0))
        .typed(Type::Ui)
        .text_color(t.ink_dim)
        .child(
            div()
                .flex_none()
                .pt(zpx(1.0))
                .text_color(ink)
                .child(icon(glyph, Size::Sm)),
        )
        .child(div().flex_1().min_w_0().child(body))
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

/// `Card`.
pub fn card(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .p(zpx(16.0))
}

/// `ErrorNote`, tracked at `id`; a dismissable one tracks its close at `<id>-dismiss`.
pub fn error_note(
    id: impl Into<SharedString>,
    error: &UiError,
    dismiss: Option<Click>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let id: SharedString = id.into();
    let close = dismiss.map(|on_click| {
        let close_id = SharedString::from(format!("{id}-dismiss"));
        tracked(
            close_id.clone(),
            div()
                .id(ElementId::Name(close_id))
                .absolute()
                .right(zpx(6.0))
                .top(zpx(6.0))
                .size(zpx(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .cursor_pointer()
                .text_color(t.bad.opacity(0.7))
                .hover(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
                .on_click(on_click)
                .child(icon(Key::Close, Size::Xs)),
        )
    });
    let padded = close.is_some();
    tracked(
        id,
        div()
            .relative()
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.bad.opacity(0.3))
            .bg(t.bad.opacity(0.1))
            .p(zpx(12.0))
            .typed(Type::Body)
            .children(close)
            .child(
                div()
                    .text_color(t.bad)
                    .when(padded, |el| el.pr(zpx(20.0)))
                    .child(error.message.clone()),
            )
            .children(
                error
                    .remedy
                    .clone()
                    .map(|r| div().mt(zpx(4.0)).text_color(t.ink_dim).child(r)),
            ),
    )
    .into_any_element()
}

/// `EmptyState`.
pub fn empty_state(title: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(zpx(8.0))
        .p(zpx(48.0))
        .child(
            div()
                .typed(Type::Title)
                .text_color(tokens(cx).ink)
                .child(title.into()),
        )
}

/// `--color-track`: `ink-dim` mixed into `panel`, 55% dark and 26.7% light.
fn track(cx: &App) -> Hsla {
    let t = tokens(cx);
    let share = match hyprlayer_ui::theme::mode(cx) {
        hyprlayer_ui::theme::Mode::Light => 0.267,
        _ => 0.55,
    };
    t.panel.blend(t.ink_dim.opacity(share))
}

/// `Toggle`'s track and knob.
fn switch(on: bool, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .relative()
        .flex_none()
        .w(zpx(34.0))
        .h(zpx(18.0))
        .rounded_full()
        .bg(if on { t.accent } else { track(cx) })
        .child(
            div()
                .absolute()
                .top(zpx(3.0))
                .left(zpx(if on { 19.0 } else { 3.0 }))
                .size(zpx(12.0))
                .rounded_full()
                .bg(t.accent_ink),
        )
}

/// `Toggle`; the caller adds `on_click` when it is enabled.
pub fn toggle(id: impl Into<SharedString>, on: bool, enabled: bool, cx: &App) -> Stateful<Div> {
    let id: SharedString = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .flex_none()
            .flex()
            .map(|el| {
                if enabled {
                    el.cursor_pointer()
                } else {
                    el.opacity(0.5)
                }
            })
            .child(switch(on, cx)),
    )
}

/// `Toggle` with its label on the left, the row filling its width.
pub fn toggle_row(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .cursor_pointer()
            .child(
                div()
                    .typed(Type::Body)
                    .text_color(tokens(cx).ink)
                    .child(label.into()),
            )
            .child(switch(on, cx)),
    )
}

/// One `SegmentedControl` option; a disabled one takes no click.
pub struct Segment {
    pub id: SharedString,
    pub label: SharedString,
    pub on: bool,
    pub disabled: bool,
    pub on_click: Option<Click>,
}

/// `SegmentedControl`; `fill` stretches the options across its width.
pub fn segmented(segments: Vec<Segment>, fill: bool, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .when(!fill, |el| el.flex_none())
        .rounded(zpx(3.0))
        .bg(t.panel_2)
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
                        .hover(move |st| st.text_color(t.ink))
                        .on_click(on_click),
                    _ => el,
                })
                .child(s.label);
            tracked(s.id, el)
        }))
}

/// `ContextMenuItem` (`MenuItem`); the caller adds `on_click` when it is enabled.
pub fn menu_item(
    id: impl Into<SharedString>,
    label: impl IntoElement,
    danger: bool,
    disabled: bool,
    hint: Option<&'static str>,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .w_full()
            .rounded(zpx(3.0))
            .px(zpx(10.0))
            .py(zpx(6.0))
            .typed(Type::Body)
            .map(|el| match (danger, disabled) {
                (_, true) => el
                    .opacity(0.5)
                    .text_color(if danger { t.bad } else { t.ink }),
                (true, false) => el
                    .cursor_pointer()
                    .text_color(t.bad)
                    .hover(move |s| s.bg(t.bad.opacity(0.1))),
                (false, false) => el
                    .cursor_pointer()
                    .text_color(t.ink)
                    .hover(move |s| s.bg(t.panel_2)),
            })
            .child(label)
            .children(hint.map(|h| {
                div()
                    .mt(zpx(2.0))
                    .typed(Type::Ui)
                    .text_color(t.warn_ink)
                    .child(h)
            })),
    )
}

/// A `Popover` menu under its trigger: a click outside closes it.
pub fn menu(
    id: &'static str,
    min_width: f32,
    items: Vec<AnyElement>,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> Div {
    placed_menu(id, min_width, items, on_dismiss, false, window, cx)
}

/// `Popover side="top"`: the caller puts it before its trigger, so it opens upward from the trigger's top.
pub fn menu_above(
    id: &'static str,
    min_width: f32,
    items: Vec<AnyElement>,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> Div {
    placed_menu(id, min_width, items, on_dismiss, true, window, cx)
}

fn placed_menu(
    id: &'static str,
    min_width: f32,
    items: Vec<AnyElement>,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    above: bool,
    window: &Window,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let size = window.viewport_size();
    let backdrop = deferred(
        anchored()
            .position(gpui::point(gpui::px(0.0), gpui::px(0.0)))
            .child(
                div()
                    .id(ElementId::Name(format!("{id}-backdrop").into()))
                    .w(size.width)
                    .h(size.height)
                    .occlude()
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        on_dismiss(window, cx)
                    }),
            ),
    )
    .with_priority(1);
    let panel = deferred(
        anchored()
            .when(above, |a| a.anchor(gpui::Anchor::BottomLeft))
            .snap_to_window_with_margin(gpui::px(8.0))
            .child(tracked(
                id,
                div()
                    .id(id)
                    .relative()
                    .map(|el| {
                        if above {
                            el.mb(zpx(4.0))
                        } else {
                            el.mt(zpx(4.0))
                        }
                    })
                    .min_w(zpx(min_width))
                    .max_h(zpx(288.0))
                    .overflow_y_scroll()
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .p(zpx(4.0))
                    .shadow_md()
                    .flex()
                    .flex_col()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(items),
            )),
    )
    .with_priority(2);
    div().child(backdrop).child(panel)
}

/// Prose with one `<code>` span, wrapping as one paragraph.
pub fn with_code(before: &str, code: &str, after: &str, color: Hsla) -> StyledText {
    let run = |len: usize, family: &'static str| TextRun {
        len,
        font: gpui::font(family),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    StyledText::new(format!("{before}{code}{after}")).with_runs(vec![
        run(before.len(), hyprlayer_ui::fonts::SANS),
        run(code.len(), hyprlayer_ui::fonts::MONO),
        run(after.len(), hyprlayer_ui::fonts::SANS),
    ])
}
