//! Floating panels are a `Popover` (ADR-0006 "Floating panels"): one anchor and one offset.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, canvas, deferred, div, point, px, Anchor, AnyElement, App, Bounds, BoxShadow, Div,
    Edges, ElementId, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    PathBuilder, Pixels, Rems, RenderOnce, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled, Window,
};
use gpui_base::{GlobalState, TextSelection};
use gpui_component::popover::Popover;
use gpui_component::Selectable;

use crate::elevation;
use crate::scale::{zpx, BASE_REM};
use crate::theme::{tokens, Mode};
use crate::track::tracked;
use crate::type_scale::{Type, Typed as _};

pub fn popover(id: impl Into<ElementId>) -> Popover {
    Popover::new(id).anchor(Anchor::TopLeft).offset(px(4.0))
}

/// A fallback context menu yields to child controls that claim the press for text editing.
pub fn context_menu_trigger(body: Div) -> Div {
    body.capture_any_mouse_down(|event, _, cx| {
        if event.button == MouseButton::Right {
            GlobalState::reset_text_selection_suppression(cx);
        }
    })
    .on_mouse_down(MouseButton::Right, |event, window, cx| {
        if window.default_prevented()
            || GlobalState::is_text_selection_suppressed(cx)
            || TextSelection::is_selectable_at(event.position, window, cx)
        {
            cx.stop_propagation();
        }
    })
}

/// `BAR_POPOVER`'s width: the title and status bars' panels (Settings, Servers).
pub const BAR_WIDTH: f32 = 306.0;
/// `Popover`'s `MARGIN` from the window's sides.
const MARGIN: f32 = 8.0;
/// Half the diagonal of `CARET`, a 9px square turned 45°.
const CARET_HALF: f32 = 6.364;

/// `Popover`'s panel: `rounded-card border border-edge bg-panel p-1 shadow-pop`.
pub fn panel(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .p(zpx(4.0))
        .flex()
        .flex_col()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .shadow(elevation::pop(cx))
}

/// `Popover` with `BAR_POPOVER`: 306 wide, `p-1.5`.
pub fn bar_panel(cx: &App) -> Div {
    panel(cx).w(zpx(BAR_WIDTH)).p(zpx(6.0))
}

/// `--elevation-pop`; GPUI's blur radius is CSS's halved.
pub fn pop_shadow(dark: bool) -> Vec<BoxShadow> {
    elevation::pop_for_mode(if dark { Mode::Dark } else { Mode::Light })
}

/// `Popover align="end"`, as a child of the trigger's positioned wrapper: `panel` hangs `offset`
/// below it with its right edge on the trigger's, over a backdrop that takes any press outside
/// and calls `dismiss`. Given the trigger's width, `caret` draws a notch over its centre.
pub fn end_aligned(
    id: &str,
    caret: Option<Rems>,
    offset: Rems,
    panel: impl IntoElement,
    dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    let rem = window.rem_size();
    let viewport = window.viewport_size();
    let backdrop = anchored().position(point(px(0.), px(0.))).child(
        div()
            .id(SharedString::from(format!("{id}:backdrop")))
            .w(viewport.width)
            .h(viewport.height)
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                dismiss(window, cx);
            }),
    );
    let margin = px(MARGIN) * (rem / px(BASE_REM));
    let placed = anchored()
        .anchor(Anchor::TopRight)
        .offset(point(px(0.), offset.to_pixels(rem)))
        .snap_to_window_with_margin(Edges {
            left: margin,
            right: margin,
            ..Edges::default()
        })
        .child(
            div()
                .relative()
                .child(panel)
                .children(caret.map(|w| notch_above(w.to_pixels(rem) / 2., t.panel, t.edge))),
        );
    div()
        .absolute()
        .top_full()
        .right_0()
        .child(deferred(div().child(backdrop).child(placed)).with_priority(1))
}

/// The notch over the panel's top border. Tauri's lands 1px right of the trigger's centre, since
/// its `left` counts from inside the border.
fn notch_above(half_trigger: Pixels, fill: Hsla, edge: Hsla) -> impl IntoElement {
    notch(-1., move |bounds| bounds.right() - half_trigger, fill, edge)
}

/// The notch under the bottom border of a panel that opens above its trigger, whose bounds the
/// trigger records as it paints. Lay it over the panel, as a sibling of it.
pub fn caret_below(trigger: Rc<Cell<Bounds<Pixels>>>, fill: Hsla, edge: Hsla) -> impl IntoElement {
    notch(1., move |_| trigger.get().center().x, fill, edge)
}

/// `CARET`, its tip towards `way`: -1 up from the top border, 1 down from the bottom one.
fn notch(
    way: f32,
    centre: impl Fn(Bounds<Pixels>) -> Pixels + 'static,
    fill: Hsla,
    edge: Hsla,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scale = window.rem_size() / px(BASE_REM);
            let half = px(CARET_HALF * scale);
            let border = if way < 0. {
                bounds.top()
            } else {
                bounds.bottom()
            };
            let (x, y) = (centre(bounds) + px(scale), border - px(way * 0.5 * scale));
            let tip = half * way;
            let mut body = PathBuilder::fill();
            body.move_to(point(x - half, y));
            body.line_to(point(x, y + tip));
            body.line_to(point(x + half, y));
            body.line_to(point(x, y - tip));
            body.close();
            if let Ok(path) = body.build() {
                window.paint_path(path, fill);
            }
            // The square's two outer borders sit inside its edges.
            let inset = px(0.707 * scale);
            let mut line = PathBuilder::stroke(px(scale));
            line.move_to(point(x - half + inset, y));
            line.line_to(point(x, y + tip - inset * way));
            line.line_to(point(x + half - inset, y));
            if let Ok(path) = line.build() {
                window.paint_path(path, edge);
            }
        },
    )
    .absolute()
    .inset_0()
}

/// Any element as a `Popover::trigger`, which takes only a `Selectable`.
#[derive(IntoElement)]
pub struct Trigger(AnyElement, bool);

pub fn trigger(el: impl IntoElement) -> Trigger {
    Trigger(el.into_any_element(), false)
}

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

/// `MenuPanel`'s first stop: the cursor's, else the checked one, else the first.
pub fn roving_start<T>(
    stops: &[T],
    is_cursor: impl Fn(&T) -> bool,
    checked: impl Fn(&T) -> bool,
) -> Option<usize> {
    (stops.iter().position(is_cursor))
        .or_else(|| stops.iter().position(checked))
        .or_else(|| (!stops.is_empty()).then_some(0))
}

/// `MenuPanel`'s moves over `len` stops: arrows without wrapping, Home and End jump.
pub fn roving_step(from: usize, len: usize, key: &str) -> Option<usize> {
    let last = len.saturating_sub(1);
    match key {
        "down" => Some((from + 1).min(last)),
        "up" => Some(from.saturating_sub(1)),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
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
        anchored().position(point(px(0.0), px(0.0))).child(
            div()
                .id(ElementId::Name(format!("{id}-backdrop").into()))
                .w(size.width)
                .h(size.height)
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_dismiss(window, cx)
                }),
        ),
    )
    .with_priority(1);
    let panel = deferred(
        anchored()
            .when(above, |a| a.anchor(Anchor::BottomLeft))
            .snap_to_window_with_margin(px(8.0))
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
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(items),
            )),
    )
    .with_priority(2);
    div().child(backdrop).child(panel)
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Context, Entity, Modifiers, Render, TestAppContext};
    use gpui_component::input::{Input, InputState};
    use gpui_component::menu::ContextMenuExt as _;
    use gpui_component::Root;

    use super::*;

    struct MenuProbe {
        input: Entity<InputState>,
        edit_opened: Rc<Cell<bool>>,
        fallback_opened: Rc<Cell<bool>>,
    }

    impl Render for MenuProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let edit = self.edit_opened.clone();
            let fallback = self.fallback_opened.clone();
            div()
                .relative()
                .size_full()
                .child(div().absolute().inset_0().context_menu(move |menu, _, _| {
                    fallback.set(true);
                    menu
                }))
                .child(context_menu_trigger(div().size_full().child(
                    Input::context_menu(Input::new(&self.input), move |menu, _, _| {
                        edit.set(true);
                        menu
                    }),
                )))
        }
    }

    #[gpui::test]
    fn the_input_menu_takes_precedence_over_the_fallback(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let edit_opened = Rc::new(Cell::new(false));
        let fallback_opened = Rc::new(Cell::new(false));
        let (_, cx) = cx.add_window_view(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let view = cx.new(|_| MenuProbe {
                input,
                edit_opened: edit_opened.clone(),
                fallback_opened: fallback_opened.clone(),
            });
            Root::new(view, window, cx)
        });

        let at = point(px(12.), px(12.));
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        cx.run_until_parked();

        assert!(edit_opened.get());
        assert!(!fallback_opened.get());
    }
}
