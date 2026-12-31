//! Floating panels are a `Popover` (ADR-0006 "Floating panels"): one anchor and one offset.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, AvailableSpace, Bounds, BoxShadow, Context, Deferred, Div, Edges,
    Element, ElementId, Entity, EntityId, FocusHandle, Global, GlobalElementId, Hsla,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, MouseButton, ParentElement,
    PathBuilder, Pixels, Position, Rems, RenderOnce, SharedString, Stateful,
    StatefulInteractiveElement as _, Style, Styled, WeakFocusHandle, Window, anchored, canvas,
    deferred, div, point, px,
};
use gpui_base::{GlobalState, TextSelection};
use gpui_component::Selectable;
use gpui_component::popover::Popover;
use gpui_component::window_paddings;

use crate::elevation;
use crate::scale::{BASE_REM, zpx};
use crate::theme::{Mode, tokens};
use crate::track::tracked;
use crate::type_scale::{Type, Typed as _};

pub fn popover(id: impl Into<ElementId>) -> Popover {
    Popover::new(id).anchor(Anchor::TopLeft).offset(px(4.0))
}

/// Panels that stay up with the page: over its content, under every modal (dialogs from 10, the
/// Navigation overlay, hosts, quit, toasts), so a modal that opens on its own covers them.
pub const PAGE_LAYER: usize = 5;
// WHY: gpui-component 0.13.0 paints dialogs at priority `10 + self.id` with a monotonic id that
// never resets, so layers above dialogs must sit out of its reach.
const ABOVE_DIALOGS: usize = usize::MAX - 1024;
pub const HOSTS_LAYER: usize = ABOVE_DIALOGS;
pub const FLOAT_LAYER: usize = ABOVE_DIALOGS + 10;
pub const TOUR_DIALOG_LAYER: usize = ABOVE_DIALOGS + 20;
pub const QUIT_LAYER: usize = ABOVE_DIALOGS + 30;
pub const TOAST_LAYER: usize = ABOVE_DIALOGS + 40;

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
        let focused = window.focused(cx);
        self.held = focused
            .clone()
            .filter(|focused| in_library_popup(focused, window, cx));
        // WHY: a menu holds the focus for a frame before it is drawn, so nothing marks it a popup yet.
        let drawn = focused.as_ref().is_none_or(|f| f.is_rendered(window));
        if drawn && self.held.is_none() {
            cx.set_global(UnderPopups(focused.map(|f| f.downgrade())));
        }
    }
}

#[derive(Default)]
struct UnderPopups(Option<WeakFocusHandle>);

impl Global for UnderPopups {}

// WHY: gpui-component's dialog hands focus back to whatever held it when it opened. From a menu's
// row that is the menu, gone by then, and a key pressed with a gone element focused reaches nothing.
pub(crate) fn focus_under_popup(window: &mut Window, cx: &mut App) {
    if !window
        .focused(cx)
        .is_some_and(|focused| in_library_popup(&focused, window, cx))
    {
        return;
    }
    let under = cx
        .try_global::<UnderPopups>()
        .and_then(|under| under.0.as_ref()?.upgrade())
        .filter(|under| under.is_rendered(window));
    match under {
        Some(under) => under.focus(window, cx),
        None => window.blur(cx),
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
    After,
    AfterEnd,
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
                Place::After => (Anchor::TopRight, Anchor::TopLeft, point(gap, px(0.))),
                Place::AfterEnd => (Anchor::BottomRight, Anchor::BottomLeft, point(gap, px(0.))),
            };
            let content = match place {
                Place::After => div()
                    .h(trigger.size.height)
                    .flex()
                    .items_center()
                    .children(panel.take())
                    .into_any_element(),
                _ => div().children(panel.take()).into_any_element(),
            };
            let mut placed = layer(
                on,
                anchored()
                    .attach(trigger, corner)
                    .anchor(anchor)
                    .offset(offset)
                    .snap_to_window_with_margin(px(MARGIN))
                    .child(content),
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

struct FullWindow(AnyElement);

impl Element for FullWindow {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let child = self.0.request_layout(window, cx);
        let style = Style {
            position: Position::Absolute,
            display: gpui::Display::Flex,
            ..Style::default()
        };
        (window.request_layout(style, [child], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // WHY: `anchored()` snaps full-window layers inward by `client_inset` on fractional scales.
        window.with_element_offset(-bounds.origin, |window| {
            self.0.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(window, cx);
    }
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
    full_window_backdrop(on, id, window, |el| {
        el.on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            dismiss(window, cx);
        })
    })
}

pub fn backdrop_any(
    on: Layer,
    id: impl Into<SharedString>,
    dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
) -> Deferred {
    full_window_backdrop(on, id, window, |el| {
        el.on_any_mouse_down(move |_, window, cx| {
            cx.stop_propagation();
            dismiss(window, cx);
        })
    })
}

fn full_window_backdrop(
    on: Layer,
    id: impl Into<SharedString>,
    window: &Window,
    wire: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
) -> Deferred {
    let viewport = window.viewport_size();
    layer(
        on,
        FullWindow(
            wire(
                div()
                    .id(ElementId::Name(id.into()))
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude(),
            )
            .into_any_element(),
        ),
    )
}

#[derive(Default)]
struct ButtonRightClick(bool);

impl gpui::Global for ButtonRightClick {}

pub(crate) fn allow_context_menu(cx: &mut App) {
    cx.default_global::<ButtonRightClick>().0 = true;
}

fn take_allow_context_menu(cx: &mut App) -> bool {
    std::mem::replace(&mut cx.default_global::<ButtonRightClick>().0, false)
}

/// A fallback context menu yields to child controls that claim the press for text editing.
pub fn context_menu_trigger(body: Div) -> Div {
    body.capture_any_mouse_down(|event, _, cx| {
        if event.button == MouseButton::Right {
            GlobalState::reset_text_selection_suppression(cx);
            cx.default_global::<ButtonRightClick>().0 = false;
        }
    })
    .on_mouse_down(MouseButton::Right, |event, window, cx| {
        let allowed = take_allow_context_menu(cx);
        if (window.default_prevented() && !allowed)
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
/// `Layer::Page`: every caller opens it from the shell's bars or a page. A panel taller than the
/// room below the trigger scrolls, so a zoomed or short window still reaches all of it: the panel
/// takes presses with `block_mouse_except_scroll`, since `occlude` would hide the wheel from it.
pub fn end_aligned<P: IntoElement, D: Fn(&mut Window, &mut App) + 'static>(
    id: &str,
    caret: Option<Rems>,
    offset: Rems,
    panel: P,
    dismiss: D,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<P, D> {
    let t = tokens(cx);
    let rem = window.rem_size();
    let margin = px(MARGIN) * (rem / px(BASE_REM));
    let offset = offset.to_pixels(rem);
    let notch = caret.map(|w| notch_above(w.to_pixels(rem) / 2., t.panel, t.edge));
    let frame = div()
        .id(ElementId::Name(format!("{id}:scroll").into()))
        .rounded(zpx(5.0))
        .shadow(elevation::pop(cx))
        .overflow_y_scroll()
        .child(panel);
    // The room below the trigger exists only from prepaint, so the panel is laid out there.
    let placed = canvas(
        move |below, window, cx| {
            // On Linux the viewport takes in the client frame's shadow below the window.
            let bottom = window.viewport_size().height - window_paddings(window).bottom;
            let room = bottom - below.origin.y - offset - margin;
            let mut placed = layer(
                Layer::Page,
                anchored()
                    .anchor(Anchor::TopRight)
                    .offset(point(px(0.), offset))
                    .snap_to_window_with_margin(Edges {
                        left: margin,
                        right: margin,
                        ..Edges::default()
                    })
                    .child(
                        div()
                            .relative()
                            .child(frame.max_h(room.max(px(0.))))
                            .children(notch),
                    ),
            )
            .into_any_element();
            placed.prepaint_as_root(below.origin, AvailableSpace::min_size(), window, cx);
            placed
        },
        |_, mut placed, window, cx| placed.paint(window, cx),
    )
    .absolute()
    .inset_0();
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
        .child(placed)
}

// WHY: the notch's `left` counts from inside the panel's 1px border.
fn notch_above(half_trigger: Pixels, fill: Hsla, edge: Hsla) -> impl IntoElement {
    notch(
        Border::Top,
        move |bounds, scale| bounds.right() - half_trigger + px(scale),
        fill,
        edge,
    )
}

/// The notch under the bottom border of a panel that opens above its trigger, whose bounds the
/// trigger records as it paints. Lay it over the panel, as a sibling of it.
pub fn caret_below(trigger: Rc<Cell<Bounds<Pixels>>>, fill: Hsla, edge: Hsla) -> impl IntoElement {
    notch(
        Border::Bottom,
        move |_, scale| trigger.get().center().x + px(scale),
        fill,
        edge,
    )
}

pub fn caret_beside(trigger: Rc<Cell<Bounds<Pixels>>>, fill: Hsla, edge: Hsla) -> impl IntoElement {
    notch(
        Border::Left,
        move |_, _| trigger.get().center().y,
        fill,
        edge,
    )
}

pub fn caret_centred(border: Border, fill: Hsla, edge: Hsla) -> impl IntoElement {
    notch(
        border,
        move |bounds, _| match border {
            Border::Top | Border::Bottom => bounds.center().x,
            Border::Left | Border::Right => bounds.center().y,
        },
        fill,
        edge,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Border {
    Top,
    Bottom,
    Left,
    Right,
}

fn notch(
    border: Border,
    centre: impl Fn(Bounds<Pixels>, f32) -> Pixels + 'static,
    fill: Hsla,
    edge: Hsla,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let scale = window.rem_size() / px(BASE_REM);
            let half = px(CARET_HALF * scale);
            let (outward, line) = match border {
                Border::Top => (-1., bounds.top()),
                Border::Bottom => (1., bounds.bottom()),
                Border::Left => (-1., bounds.left()),
                Border::Right => (1., bounds.right()),
            };
            let at = |along: Pixels, across: Pixels| match border {
                Border::Top | Border::Bottom => point(along, across),
                Border::Left | Border::Right => point(across, along),
            };
            let (mid, rim) = (centre(bounds, scale), line - px(outward * 0.5 * scale));
            let tip = half * outward;
            let mut body = PathBuilder::fill();
            body.move_to(at(mid - half, rim));
            body.line_to(at(mid, rim + tip));
            body.line_to(at(mid + half, rim));
            body.line_to(at(mid, rim - tip));
            body.close();
            if let Ok(path) = body.build() {
                window.paint_path(path, fill);
            }
            // The square's two outer borders sit inside its edges.
            let inset = px(0.707 * scale);
            let mut stroke = PathBuilder::stroke(px(scale));
            stroke.move_to(at(mid - half + inset, rim));
            stroke.line_to(at(mid, rim + tip - inset * outward));
            stroke.line_to(at(mid + half - inset, rim));
            if let Ok(path) = stroke.build() {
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
