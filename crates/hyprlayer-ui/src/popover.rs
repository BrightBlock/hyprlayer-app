//! Floating panels are a `Popover` (ADR-0006 "Floating panels"): one anchor and one offset.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, canvas, deferred, div, point, px, Anchor, AnyElement, App, AvailableSpace, Bounds,
    BoxShadow, Context, Deferred, Div, Edges, ElementId, Entity, EntityId, FocusHandle, Global,
    Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, PathBuilder, Pixels, Rems,
    RenderOnce, SharedString, Stateful, StatefulInteractiveElement as _, Styled, Window,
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

/// Panels that stay up with the page: over its content, under every modal (dialogs from 10, the
/// Navigation overlay, hosts, quit, toasts), so a modal that opens on its own covers them.
pub const PAGE_LAYER: usize = 5;
/// Menus a click opens inside a dialog or modal layer: gpui-component's popup priority, over it.
pub const FLOAT_LAYER: usize = gpui_base::POPUP_PRIORITY;

/// Which of the two layers a floating panel paints on. A panel opened inside another on the same
/// layer is deferred a round later, so it paints over its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// `PAGE_LAYER`: anything shown from the page, the shell's bars and its docks.
    Page,
    /// `FLOAT_LAYER`: a menu opened from inside a dialog or modal layer.
    Menu,
}

impl Layer {
    pub fn priority(self) -> usize {
        match self {
            Layer::Page => PAGE_LAYER,
            Layer::Menu => FLOAT_LAYER,
        }
    }
}

/// Lifts `el` out of its parent's paint order and clip onto `on`: it paints after the window's
/// tree, wherever its parent sits in a scroll area or an `overflow_hidden` card.
pub fn layer(on: Layer, el: impl IntoElement) -> Deferred {
    deferred(el).with_priority(on.priority())
}

/// gpui-component's own popups (`Popover`, dropdown and context menus) and the menu-layer panels
/// (`select`'s list, the hosts row menu, `FolderCombo` in a dialog) paint at the popup priority,
/// over every modal, and nothing closed them when a modal opened on its own: the hosts layer on a
/// dropped connection, quit on ⌘Q, a dialog from a shortcut or over another dialog. The root view
/// calls [`PopupsUnderModals::frame`] every render with how deep the app's own modals stack; a
/// dialog opened through [`crate::dialog::open`] counts too, since gpui-component keeps its stack
/// private. When either rises, the library popup that had focus gets `Cancel`, which closes it as
/// Escape would, and every panel registered with [`close_under_modal`] closes. A popup opened
/// inside a modal stays open until another modal opens over it.
#[derive(Default)]
pub struct PopupsUnderModals {
    held: Option<FocusHandle>,
    modals: usize,
    opened: u64,
}

impl PopupsUnderModals {
    pub fn frame(&mut self, modals: usize, window: &mut Window, cx: &mut App) {
        let opened = cx.try_global::<DialogsOpened>().map_or(0, |d| d.0);
        if modals > self.modals || opened > self.opened {
            if let Some(held) = self.held.take() {
                // After this frame: the popup's handlers may update the view that is rendering.
                window.defer(cx, move |window, cx| {
                    held.dispatch_action(&gpui_base::actions::Cancel, window, cx)
                });
            }
            window.defer(cx, |_, cx| close_open_menus(cx));
        }
        (self.modals, self.opened) = (modals, opened);
        self.held = window
            .focused(cx)
            .filter(|focused| in_library_popup(focused, window, cx));
    }
}

/// How many dialogs [`crate::dialog::open`] has opened: gpui-component counts its stack privately.
#[derive(Default)]
struct DialogsOpened(u64);

impl Global for DialogsOpened {}

pub(crate) fn note_dialog_opened(cx: &mut App) {
    cx.default_global::<DialogsOpened>().0 += 1;
}

/// Menu-layer panels that hold no focus to send `Cancel` to, by owner: what closes each.
#[derive(Default)]
struct OpenMenus(Vec<(EntityId, Close)>);

type Close = Box<dyn Fn(&mut App)>;

impl Global for OpenMenus {}

/// Registers `owner`'s open menu-layer panel for `PopupsUnderModals` to close with `close` when a
/// modal opens over it. Call it whenever the panel opens or renders: an owner is kept once.
pub fn close_under_modal<T: 'static>(
    owner: &Entity<T>,
    close: fn(&mut T, &mut Context<T>),
    cx: &mut App,
) {
    let (id, weak) = (owner.entity_id(), owner.downgrade());
    let menus = &mut cx.default_global::<OpenMenus>().0;
    if !menus.iter().any(|(open, _)| *open == id) {
        menus.push((
            id,
            Box::new(move |cx| {
                let _ = weak.update(cx, |owner, cx| {
                    close(owner, cx);
                    cx.notify();
                });
            }),
        ));
    }
}

fn close_open_menus(cx: &mut App) {
    let menus = std::mem::take(&mut cx.default_global::<OpenMenus>().0);
    menus.iter().for_each(|(_, close)| close(cx));
}

#[cfg(test)]
pub(crate) fn open_menu_count(cx: &App) -> usize {
    cx.try_global::<OpenMenus>().map_or(0, |m| m.0.len())
}

/// Whether `focused` is inside a gpui-component popup, by its key contexts in the last frame.
/// Checked only once the handle was drawn: before the first frame there is no dispatch tree.
fn in_library_popup(focused: &FocusHandle, window: &Window, cx: &App) -> bool {
    window.is_action_available_in(&gpui_base::actions::Cancel, focused, cx)
        && window
            .context_stack()
            .iter()
            .any(|c| c.contains("PopupMenu") || c.contains("PopoverContent"))
}

/// The corner of its trigger a floating panel hangs from, and the way it opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Under the trigger, left edges aligned.
    BelowStart,
    /// Under the trigger, right edges aligned.
    BelowEnd,
    /// Over the trigger, left edges aligned.
    AboveStart,
    /// Over the trigger, right edges aligned.
    AboveEnd,
    /// Left of the trigger, top edges aligned.
    Before,
}

/// A floating panel as a child of its trigger's `.relative()` wrapper, on `on`: hung from
/// `place`'s side `gap` away, flipped to the other side of the trigger when that side has more
/// room, then snapped inside the window with `MARGIN` to spare.
pub fn float(on: Layer, place: Place, gap: Rems, panel: impl IntoElement) -> impl IntoElement {
    let mut panel = Some(panel.into_any_element());
    // The trigger's bounds exist only from prepaint, so the panel is laid out there.
    canvas(
        move |trigger, window, cx| {
            let gap = gap.to_pixels(window.rem_size());
            let (corner, anchor, offset) = match place {
                Place::BelowStart => (Anchor::BottomLeft, Anchor::TopLeft, point(px(0.), gap)),
                Place::BelowEnd => (Anchor::BottomRight, Anchor::TopRight, point(px(0.), gap)),
                Place::AboveStart => (Anchor::TopLeft, Anchor::BottomLeft, point(px(0.), -gap)),
                Place::AboveEnd => (Anchor::TopRight, Anchor::BottomRight, point(px(0.), -gap)),
                Place::Before => (Anchor::TopLeft, Anchor::TopRight, point(-gap, px(0.))),
            };
            let mut placed = layer(
                on,
                anchored()
                    .attach(trigger, corner)
                    .anchor(anchor)
                    .offset(offset)
                    .snap_to_window_with_margin(px(MARGIN))
                    .children(panel.take()),
            )
            .into_any_element();
            placed.prepaint_as_root(trigger.origin, AvailableSpace::min_size(), window, cx);
            placed
        },
        |_, mut placed, window, cx| placed.paint(window, cx),
    )
    .absolute()
    .inset_0()
}

/// The window-sized catcher under a click-opened panel: a press outside it calls `dismiss`
/// and reaches nothing below. Render it before the panel, on the panel's layer, so the panel
/// paints over it and a modal over both still takes its own clicks.
pub fn backdrop(
    on: Layer,
    id: impl Into<SharedString>,
    dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
) -> Deferred {
    let viewport = window.viewport_size();
    layer(
        on,
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .id(ElementId::Name(id.into()))
                .w(viewport.width)
                .h(viewport.height)
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    dismiss(window, cx);
                }),
        ),
    )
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
/// and calls `dismiss`. Given the trigger's width, `caret` draws a notch over its centre. On
/// `Layer::Page`: every caller opens it from the shell's bars or a page.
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
        .child(backdrop(
            Layer::Page,
            format!("{id}:backdrop"),
            dismiss,
            window,
        ))
        .child(layer(Layer::Page, placed))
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

/// A `Popover` menu under its trigger, on `Layer::Page`: a click outside closes it.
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
    let backdrop = backdrop(Layer::Page, format!("{id}-backdrop"), on_dismiss, window);
    let panel = layer(
        Layer::Page,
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
    );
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

    /// Where the probe's trigger sits in the window.
    #[derive(Clone, Copy, PartialEq)]
    enum Spot {
        TopLeft,
        TopRight,
        /// In the window's last 40px, its card the page's last row.
        Bottom,
    }

    /// A card that clips, holding a trigger whose panel hangs below it, then a later sibling
    /// under the panel: the case where a plain absolute child painted behind the next card.
    struct FloatProbe {
        place: Place,
        spot: Spot,
        panel_bounds: Rc<Cell<Bounds<Pixels>>>,
        panel_pressed: Rc<Cell<bool>>,
        sibling_pressed: Rc<Cell<bool>>,
    }

    impl Render for FloatProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let bounds = self.panel_bounds.clone();
            let panel_pressed = self.panel_pressed.clone();
            let sibling_pressed = self.sibling_pressed.clone();
            let panel = div()
                .id("panel")
                .w(px(160.))
                .h(px(120.))
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, _, _| panel_pressed.set(true))
                .child(
                    canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                );
            let trigger = div()
                .relative()
                .size(px(20.))
                .when(self.spot == Spot::TopRight, |el| el.ml_auto())
                .child(float(Layer::Page, self.place, Rems(0.25), panel));
            let card = div().flex().h(px(40.)).overflow_hidden().child(trigger);
            let sibling = div()
                .id("sibling")
                .flex_1()
                .on_mouse_down(MouseButton::Left, move |_, _, _| sibling_pressed.set(true));
            let page = div().size_full().flex().flex_col();
            match self.spot {
                Spot::Bottom => page.child(sibling).child(card),
                _ => page.child(card).child(sibling),
            }
        }
    }

    struct Seen {
        panel_bounds: Rc<Cell<Bounds<Pixels>>>,
        panel_pressed: Rc<Cell<bool>>,
        sibling_pressed: Rc<Cell<bool>>,
    }

    fn float_probe(
        place: Place,
        spot: Spot,
        cx: &mut TestAppContext,
    ) -> (Seen, &mut gpui::VisualTestContext) {
        let seen = Seen {
            panel_bounds: Rc::new(Cell::new(Bounds::default())),
            panel_pressed: Rc::new(Cell::new(false)),
            sibling_pressed: Rc::new(Cell::new(false)),
        };
        let probe = FloatProbe {
            place,
            spot,
            panel_bounds: seen.panel_bounds.clone(),
            panel_pressed: seen.panel_pressed.clone(),
            sibling_pressed: seen.sibling_pressed.clone(),
        };
        let (_, cx) = cx.add_window_view(|_, _| probe);
        cx.run_until_parked();
        (seen, cx)
    }

    #[gpui::test]
    fn a_floating_panel_escapes_its_cards_clip_and_covers_later_siblings(cx: &mut TestAppContext) {
        let (seen, cx) = float_probe(Place::BelowStart, Spot::TopLeft, cx);
        let b = seen.panel_bounds.get();
        assert_eq!(
            b.size,
            gpui::size(px(160.), px(120.)),
            "drawn whole, not clipped"
        );
        assert_eq!(b.origin.y, px(24.), "4px under the 20px trigger");

        let at = point(px(40.), px(100.));
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        assert!(seen.panel_pressed.get(), "the panel takes the press");
        assert!(
            !seen.sibling_pressed.get(),
            "the card painted after it sits underneath"
        );
    }

    #[gpui::test]
    fn a_floating_panel_at_the_windows_edge_snaps_inside_it(cx: &mut TestAppContext) {
        let (seen, cx) = float_probe(Place::BelowStart, Spot::TopRight, cx);
        let viewport = cx.update(|window, _| window.viewport_size());
        let b = seen.panel_bounds.get();
        assert!(b.size.width > px(0.));
        assert!(
            b.right() <= viewport.width - px(MARGIN),
            "{b:?} inside {viewport:?}"
        );
    }

    #[gpui::test]
    fn a_floating_panel_before_its_trigger_hangs_left_of_it(cx: &mut TestAppContext) {
        let (seen, cx) = float_probe(Place::Before, Spot::TopRight, cx);
        let viewport = cx.update(|window, _| window.viewport_size());
        let b = seen.panel_bounds.get();
        assert_eq!(b.right(), viewport.width - px(20.) - px(4.));
        assert_eq!(b.origin.y, px(0.));
    }

    #[gpui::test]
    fn a_floating_panel_with_no_room_below_flips_above_its_trigger(cx: &mut TestAppContext) {
        let (seen, cx) = float_probe(Place::BelowStart, Spot::Bottom, cx);
        let viewport = cx.update(|window, _| window.viewport_size());
        let trigger_top = viewport.height - px(40.);
        let b = seen.panel_bounds.get();
        assert_eq!(b.size.height, px(120.));
        assert_eq!(
            b.bottom(),
            trigger_top - px(4.),
            "4px over the trigger, not on it"
        );
    }

    /// A panel on `on` and, after it, a modal's window-sized scrim at the hosts layer's 30.
    struct ScrimProbe {
        on: Layer,
        panel_pressed: Rc<Cell<bool>>,
        scrim_pressed: Rc<Cell<bool>>,
    }

    impl Render for ScrimProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (panel, scrim) = (self.panel_pressed.clone(), self.scrim_pressed.clone());
            div()
                .size_full()
                .child(layer(
                    self.on,
                    div()
                        .id("panel")
                        .absolute()
                        .top(px(10.))
                        .left(px(10.))
                        .size(px(100.))
                        .occlude()
                        .on_mouse_down(MouseButton::Left, move |_, _, _| panel.set(true)),
                ))
                .child(
                    deferred(
                        div()
                            .id("scrim")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_mouse_down(MouseButton::Left, move |_, _, _| scrim.set(true)),
                    )
                    .with_priority(30),
                )
        }
    }

    fn press_under_scrim(on: Layer, cx: &mut TestAppContext) -> (bool, bool) {
        let panel_pressed = Rc::new(Cell::new(false));
        let scrim_pressed = Rc::new(Cell::new(false));
        let probe = ScrimProbe {
            on,
            panel_pressed: panel_pressed.clone(),
            scrim_pressed: scrim_pressed.clone(),
        };
        let (_, cx) = cx.add_window_view(|_, _| probe);
        cx.run_until_parked();
        let at = point(px(50.), px(50.));
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        (panel_pressed.get(), scrim_pressed.get())
    }

    #[gpui::test]
    fn a_page_panel_stays_under_a_modal_that_opens_over_it(cx: &mut TestAppContext) {
        assert_eq!(press_under_scrim(Layer::Page, cx), (false, true));
    }

    #[gpui::test]
    fn a_menu_opened_inside_a_modal_paints_over_it(cx: &mut TestAppContext) {
        assert_eq!(press_under_scrim(Layer::Menu, cx), (true, false));
    }

    /// A dialog at gpui-component's dialog priority with a menu nested in it, as `FolderCombo`'s
    /// list is in "Move to folder". Each canvas notes when it paints.
    struct NestedProbe {
        on: Layer,
        painted: Rc<std::cell::RefCell<Vec<&'static str>>>,
    }

    impl Render for NestedProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let note = |name: &'static str, painted: &Rc<std::cell::RefCell<Vec<_>>>| {
                let painted = painted.clone();
                canvas(
                    |_, _, _| {},
                    move |_, _, _, _| painted.borrow_mut().push(name),
                )
            };
            div().size_full().child(
                deferred(
                    div()
                        .absolute()
                        .inset_0()
                        .child(note("dialog", &self.painted).absolute().inset_0())
                        .child(layer(self.on, note("menu", &self.painted).size(px(10.)))),
                )
                .with_priority(10),
            )
        }
    }

    fn nested_paint_order(on: Layer, cx: &mut TestAppContext) -> Vec<&'static str> {
        let painted = Rc::new(std::cell::RefCell::new(Vec::new()));
        let probe = NestedProbe {
            on,
            painted: painted.clone(),
        };
        let (_, cx) = cx.add_window_view(|_, _| probe);
        cx.run_until_parked();
        let order = painted.borrow().clone();
        order
    }

    #[gpui::test]
    fn a_menu_nested_in_a_dialog_paints_over_it(cx: &mut TestAppContext) {
        assert_eq!(nested_paint_order(Layer::Menu, cx)[..2], ["dialog", "menu"]);
    }

    #[gpui::test]
    fn a_page_panel_nested_in_a_dialog_paints_under_it(cx: &mut TestAppContext) {
        assert_eq!(nested_paint_order(Layer::Page, cx)[..2], ["menu", "dialog"]);
    }

    /// A page with a gpui-component `Popover` open on it, then a modal scrim that opens on its
    /// own, as the hosts layer does when the connection drops.
    struct LibraryProbe {
        popups: Option<PopupsUnderModals>,
        open: bool,
        modal: bool,
        popup_pressed: Rc<Cell<bool>>,
        scrim_pressed: Rc<Cell<bool>>,
    }

    impl Render for LibraryProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if let Some(popups) = self.popups.as_mut() {
                popups.frame(usize::from(self.modal), window, cx);
            }
            let (popup, scrim) = (self.popup_pressed.clone(), self.scrim_pressed.clone());
            let this = cx.weak_entity();
            div()
                .size_full()
                .child(
                    popover("library")
                        .trigger(trigger(div().id("trigger").size(px(20.))))
                        .open(self.open)
                        .on_open_change(move |open, _, cx| {
                            let _ = this.update(cx, |p, cx| {
                                p.open = *open;
                                cx.notify();
                            });
                        })
                        .content(move |_, _, _| {
                            let popup = popup.clone();
                            div()
                                .id("popup")
                                .size(px(200.))
                                .on_mouse_down(MouseButton::Left, move |_, _, _| popup.set(true))
                        }),
                )
                .when(self.modal, |el| {
                    el.child(
                        deferred(
                            div()
                                .id("scrim")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .on_mouse_down(MouseButton::Left, move |_, _, _| scrim.set(true)),
                        )
                        .with_priority(30),
                    )
                })
        }
    }

    /// Opens the popup, then the modal, then presses where the popup was: (popup still open,
    /// popup pressed, scrim pressed).
    fn press_after_a_modal_opens(track: bool, cx: &mut TestAppContext) -> (bool, bool, bool) {
        cx.update(gpui_component::init);
        let popup_pressed = Rc::new(Cell::new(false));
        let scrim_pressed = Rc::new(Cell::new(false));
        let probe = cx.new(|_| LibraryProbe {
            popups: track.then(PopupsUnderModals::default),
            open: true,
            modal: false,
            popup_pressed: popup_pressed.clone(),
            scrim_pressed: scrim_pressed.clone(),
        });
        let (_, cx) = cx.add_window_view({
            let probe = probe.clone();
            move |window, cx| Root::new(probe, window, cx)
        });
        cx.run_until_parked();
        // The popup takes focus after the frame it opens in; the app draws again on that change.
        probe.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        probe.update(cx, |p, cx| {
            p.modal = true;
            cx.notify();
        });
        cx.run_until_parked();
        let at = point(px(100.), px(120.));
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        let open = probe.read_with(cx, |p, _| p.open);
        (open, popup_pressed.get(), scrim_pressed.get())
    }

    #[gpui::test]
    fn a_library_popup_closes_when_a_modal_opens_over_it(cx: &mut TestAppContext) {
        assert_eq!(press_after_a_modal_opens(true, cx), (false, false, true));
    }

    #[gpui::test]
    fn untracked_a_library_popup_takes_the_press_over_a_later_modal(cx: &mut TestAppContext) {
        assert_eq!(press_after_a_modal_opens(false, cx), (true, true, false));
    }

    /// A menu-layer panel's owner that holds no focus, as the hosts row menu and `FolderCombo` do.
    struct Panel {
        open: bool,
    }

    /// A root that reports `depth` app modals and stacks gpui-component dialogs through
    /// `dialog::open`, with a menu-layer panel opened inside the first one.
    struct StackProbe {
        popups: PopupsUnderModals,
        depth: usize,
    }

    impl Render for StackProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            use gpui_component::WindowExt as _;
            let modals = self.depth + usize::from(window.has_active_dialog(cx));
            self.popups.frame(modals, window, cx);
            div().size_full()
        }
    }

    fn stack_probe(
        cx: &mut TestAppContext,
    ) -> (
        Entity<StackProbe>,
        Entity<Panel>,
        &mut gpui::VisualTestContext,
    ) {
        cx.update(gpui_component::init);
        let probe = cx.new(|_| StackProbe {
            popups: PopupsUnderModals::default(),
            depth: 1,
        });
        let (_, vcx) = cx.add_window_view({
            let probe = probe.clone();
            move |window, cx| Root::new(probe, window, cx)
        });
        vcx.run_until_parked();
        let panel = vcx.update(|_, cx| {
            let panel = cx.new(|_| Panel { open: true });
            close_under_modal(&panel, |p, _| p.open = false, cx);
            panel
        });
        vcx.run_until_parked();
        (probe, panel, vcx)
    }

    #[gpui::test]
    fn a_menu_closes_when_a_dialog_opens_over_the_dialog_it_sits_in(cx: &mut TestAppContext) {
        let (probe, panel, cx) = stack_probe(cx);
        cx.update(|window, cx| {
            crate::dialog::open(window, cx, |d, _, _| d);
        });
        probe.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        // The first dialog: the panel opens inside it after, and stays open.
        let reopened = cx.update(|_, cx| {
            panel.update(cx, |p, _| p.open = true);
            close_under_modal(&panel, |p, _| p.open = false, cx);
            panel.read(cx).open
        });
        probe.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(reopened && panel.read_with(cx, |p, _| p.open));

        cx.update(|window, cx| {
            crate::dialog::open(window, cx, |d, _, _| d);
        });
        probe.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |p, _| p.open));
    }

    #[gpui::test]
    fn a_menu_closes_when_an_app_modal_stacks_on_another(cx: &mut TestAppContext) {
        let (probe, panel, cx) = stack_probe(cx);
        assert!(panel.read_with(cx, |p, _| p.open));
        probe.update(cx, |p, cx| {
            p.depth = 2;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |p, _| p.open));
    }

    #[gpui::test]
    fn a_menu_is_registered_once_however_often_it_opens(cx: &mut TestAppContext) {
        let panel = cx.new(|_| Panel { open: true });
        cx.update(|cx| {
            (0..3).for_each(|_| close_under_modal(&panel, |p, _| p.open = false, cx));
            assert_eq!(open_menu_count(cx), 1);
        });
    }
}
