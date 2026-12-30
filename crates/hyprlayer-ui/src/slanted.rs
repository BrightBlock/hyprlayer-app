use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AbsoluteLength, AnyElement, App, BorderStyle, Bounds, Corners, CursorStyle, DefiniteLength,
    DispatchPhase, Display, Edges, Element, ElementId, FocusHandle, Global, GlobalElementId,
    Hitbox, Hsla, InspectorElementId, InteractiveElement, Interactivity, KeyBinding, LayoutId,
    Length, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NoAction, PaintQuad,
    ParentElement, PathBuilder, Pixels, Point, Rems, StatefulInteractiveElement, StyleRefinement,
    Styled, Visibility, WeakFocusHandle, Window, point, px, rems, rgba, size,
};

use crate::scale::{BASE_REM, zpx};
use crate::theme::{self, Tokens, tokens};

pub const SLANT_TAN: f32 = 9.0 / 38.0;
const SLANT_SEC: f32 = 1.027_663_5;
const SLANT_PAD_RATIO: f32 = 0.55;
const MIN_SLANT_PAD: f32 = 4.5;
const RING_GAP: f32 = 2.0;
const RING_WIDTH: f32 = 2.0;
const KEY_CONTEXT: &str = "SlantedButton";

pub fn slant_pad(height: f32) -> f32 {
    (height * SLANT_TAN * SLANT_PAD_RATIO).max(MIN_SLANT_PAD)
}

#[derive(Default)]
struct SlantFocusRegistry {
    handles: Vec<WeakFocusHandle>,
}

impl Global for SlantFocusRegistry {}

#[derive(Default)]
struct SlantKeysBound;

impl Global for SlantKeysBound {}

fn ensure_keys(cx: &mut App) {
    if cx.has_global::<SlantKeysBound>() {
        return;
    }
    cx.set_global(SlantKeysBound);
    cx.bind_keys([KeyBinding::new("enter", NoAction, Some(KEY_CONTEXT))]);
}

fn register_auto_focus(handle: &FocusHandle, cx: &mut App) {
    let registry = cx.default_global::<SlantFocusRegistry>();
    registry.handles.retain(|w| w.upgrade().is_some());
    if !registry
        .handles
        .iter()
        .any(|w| w.upgrade().is_some_and(|h| h == *handle))
    {
        registry.handles.push(handle.downgrade());
    }
}

pub(crate) fn is_auto_focus(handle: &FocusHandle, cx: &App) -> bool {
    cx.try_global::<SlantFocusRegistry>().is_some_and(|r| {
        r.handles
            .iter()
            .any(|w| w.upgrade().is_some_and(|h| h == *handle))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlantTone {
    Accent,
    Ship,
}

#[derive(Clone)]
struct SlantSpec {
    tone: SlantTone,
    inert: bool,
    tab_stop: bool,
    default_height: f32,
    padded: bool,
    focus_handle: Option<FocusHandle>,
    focus_always: bool,
}

#[derive(Clone)]
struct SquareSpec {
    tab_stop: bool,
    accent: bool,
    inert: bool,
    applied: bool,
    hover_bg: Option<Hsla>,
    focus_handle: Option<FocusHandle>,
}

#[derive(Default)]
struct SlantState {
    focus: Option<FocusHandle>,
    hovered: Rc<Cell<bool>>,
    pressed: Rc<Cell<bool>>,
}

pub struct ButtonFrame {
    interactivity: Interactivity,
    children: Vec<AnyElement>,
    slant: Option<SlantSpec>,
    square: Option<SquareSpec>,
}

pub struct ButtonLayoutState {
    child_layout_ids: Vec<LayoutId>,
}

pub struct ButtonPrepaintState {
    hitbox: Option<Hitbox>,
    focus: Option<FocusHandle>,
}

impl ButtonFrame {
    pub fn square(id: impl Into<ElementId>) -> Self {
        let mut interactivity = Interactivity::default();
        interactivity.element_id = Some(id.into());
        Self {
            interactivity,
            children: Vec::new(),
            slant: None,
            square: None,
        }
    }

    pub fn square_tab(id: impl Into<ElementId>, inert: bool, hover_bg: Hsla) -> Self {
        let mut interactivity = Interactivity::default();
        interactivity.element_id = Some(id.into());
        Self {
            interactivity,
            children: Vec::new(),
            slant: None,
            square: Some(SquareSpec {
                tab_stop: true,
                accent: false,
                inert,
                applied: false,
                hover_bg: Some(hover_bg),
                focus_handle: None,
            }),
        }
    }

    pub fn square_accent(id: impl Into<ElementId>, inert: bool, cx: &App) -> Self {
        let mut interactivity = Interactivity::default();
        interactivity.element_id = Some(id.into());
        let hover_bg = tokens(cx).accent_hover;
        Self {
            interactivity,
            children: Vec::new(),
            slant: None,
            square: Some(SquareSpec {
                tab_stop: true,
                accent: true,
                inert,
                applied: false,
                hover_bg: Some(hover_bg),
                focus_handle: None,
            }),
        }
    }

    pub fn slanted(id: impl Into<ElementId>, default_height: f32, inert: bool, cx: &App) -> Self {
        Self::slanted_with(id, SlantTone::Accent, default_height, inert, cx)
    }

    pub fn slanted_ship(
        id: impl Into<ElementId>,
        default_height: f32,
        inert: bool,
        cx: &App,
    ) -> Self {
        Self::slanted_with(id, SlantTone::Ship, default_height, inert, cx)
    }

    fn slanted_with(
        id: impl Into<ElementId>,
        tone: SlantTone,
        default_height: f32,
        inert: bool,
        cx: &App,
    ) -> Self {
        let mut interactivity = Interactivity::default();
        interactivity.element_id = Some(id.into());
        let mut frame = Self {
            interactivity,
            children: Vec::new(),
            slant: Some(SlantSpec {
                tone,
                inert,
                tab_stop: true,
                default_height,
                padded: false,
                focus_handle: None,
                focus_always: false,
            }),
            square: None,
        };
        frame.apply_slant_text_and_cursor(cx);
        if !inert {
            frame = frame
                .on_mouse_down(MouseButton::Left, |_, window, _| {
                    window.prevent_default();
                })
                .on_mouse_down(MouseButton::Right, |_, window, cx| {
                    window.prevent_default();
                    crate::popover::allow_context_menu(cx);
                });
        }
        frame
    }

    pub fn is_slanted(&self) -> bool {
        self.slant.is_some()
    }

    pub fn no_tab_stop(mut self) -> Self {
        if let Some(spec) = &mut self.slant {
            spec.tab_stop = false;
        }
        if let Some(spec) = &mut self.square {
            spec.tab_stop = false;
        }
        self
    }

    pub fn inert(mut self, inert: bool, cx: &App) -> Self {
        if let Some(spec) = &mut self.slant {
            spec.inert = inert;
            self.apply_slant_text_and_cursor(cx);
        } else if let Some(spec) = &mut self.square {
            spec.inert = inert;
        } else if inert {
            self.interactivity.base_style.opacity = Some(0.5);
            self.interactivity.base_style.mouse_cursor = None;
        }
        self
    }

    pub fn with_focus(mut self, handle: &FocusHandle, always: bool) -> Self {
        if let Some(spec) = &mut self.slant {
            spec.focus_handle = Some(handle.clone());
            spec.focus_always = always;
        } else if let Some(spec) = &mut self.square {
            spec.focus_handle = Some(handle.clone());
        }
        self.track_focus(handle)
    }

    fn apply_slant_text_and_cursor(&mut self, cx: &App) {
        let Some(spec) = &self.slant else {
            return;
        };
        let t = tokens(cx);
        self.interactivity.base_style.text.color = Some(match (spec.tone, spec.inert) {
            (SlantTone::Accent, true) => faded_ink(&t),
            (SlantTone::Accent, false) => t.accent_ink,
            (SlantTone::Ship, true) => t.ship.opacity(0.5),
            (SlantTone::Ship, false) => t.ship,
        });
        self.interactivity.base_style.mouse_cursor =
            (!spec.inert).then_some(CursorStyle::PointingHand);
    }
}

pub fn faded_ink(t: &Tokens) -> Hsla {
    theme::disabled_ink(t)
}

fn pressed_fill(t: &Tokens) -> Hsla {
    if t.accent.l > 0.25 {
        t.accent.blend(rgba(0x00000038).into())
    } else {
        t.accent.blend(t.surface.opacity(0.22))
    }
}

fn fill_color(t: &Tokens, tone: SlantTone, inert: bool, pressed: bool, hovered: bool) -> Hsla {
    match tone {
        SlantTone::Accent => {
            if inert {
                theme::disabled_fill(t)
            } else if pressed {
                pressed_fill(t)
            } else if hovered {
                t.accent_hover
            } else {
                t.accent
            }
        }
        SlantTone::Ship => {
            let alpha = if inert {
                0.075
            } else if pressed {
                0.32
            } else if hovered {
                0.25
            } else {
                0.15
            };
            t.ship.opacity(alpha)
        }
    }
}

fn border_color(t: &Tokens, tone: SlantTone, inert: bool) -> Option<Hsla> {
    match tone {
        SlantTone::Accent => None,
        SlantTone::Ship => Some(t.ship.opacity(if inert { 0.25 } else { 0.5 })),
    }
}

fn add_rems(slot: &mut Option<DefiniteLength>, extra: Rems, rem: Pixels) {
    let base = match *slot {
        Some(DefiniteLength::Absolute(AbsoluteLength::Rems(r))) => r,
        Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(p))) => {
            rems(f32::from(p) / f32::from(rem))
        }
        _ => rems(0.0),
    };
    *slot = Some(DefiniteLength::Absolute(AbsoluteLength::Rems(rems(
        base.0 + extra.0,
    ))));
}

fn resolved_height_css(style: &StyleRefinement, default_height: f32, rem: Pixels) -> f32 {
    match style.size.height {
        Some(Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Rems(r)))) => r.0 * BASE_REM,
        Some(Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(p)))) => {
            let zoom = f32::from(rem) / BASE_REM;
            if zoom > 0.0 {
                f32::from(p) / zoom
            } else {
                default_height
            }
        }
        _ => default_height,
    }
}

fn paint_parallelogram(bounds: Bounds<Pixels>, fill: Hsla, window: &mut Window) -> f32 {
    let scale = window.scale_factor();
    let snap = |v: Pixels| px((f32::from(v) * scale).round() / scale);
    let (x0, x1) = (snap(bounds.left()), snap(bounds.right()));
    let (y0, y1) = (snap(bounds.top()), snap(bounds.bottom()));
    let (w, h) = (f32::from(x1) - f32::from(x0), f32::from(y1) - f32::from(y0));
    if w <= 0.0 || h <= 0.0 {
        return 0.0;
    }
    let s = (h * SLANT_TAN).min(w * 0.45);
    let spx = px(s);
    let mut path = PathBuilder::fill();
    path.move_to(point(x0 + spx, y0));
    path.line_to(point(x1, y0));
    path.line_to(point(x1 - spx, y1));
    path.line_to(point(x0, y1));
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, fill);
    }
    s
}

fn add_offset_contour(path: &mut PathBuilder, x0: f32, x1: f32, y0: f32, y1: f32, s: f32, d: f32) {
    let dt = d * SLANT_TAN;
    let ds = d * SLANT_SEC;
    let ty = px(y0 - d);
    let by = px(y1 + d);
    path.move_to(point(px(x0 + s + dt - ds), ty));
    path.line_to(point(px(x1 + dt + ds), ty));
    path.line_to(point(px(x1 - s - dt + ds), by));
    path.line_to(point(px(x0 - dt - ds), by));
    path.close();
}

fn paint_slanted_border(bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let (x0, x1) = (
        snap(f32::from(bounds.left())),
        snap(f32::from(bounds.right())),
    );
    let (y0, y1) = (
        snap(f32::from(bounds.top())),
        snap(f32::from(bounds.bottom())),
    );
    let (w, h) = (x1 - x0, y1 - y0);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let s = (h * SLANT_TAN).min(w * 0.45);
    let stroke = snap(1.0_f32.max(1.0 / scale));
    let mut path = PathBuilder::fill();
    add_offset_contour(&mut path, x0, x1, y0, y1, s, 0.0);
    add_offset_contour(&mut path, x0, x1, y0, y1, s, -stroke);
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint_focus_ring(bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let (x0, x1) = (
        snap(f32::from(bounds.left())),
        snap(f32::from(bounds.right())),
    );
    let (y0, y1) = (
        snap(f32::from(bounds.top())),
        snap(f32::from(bounds.bottom())),
    );
    let (w, h) = (x1 - x0, y1 - y0);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let s = (h * SLANT_TAN).min(w * 0.45);
    let zoom = f32::from(window.rem_size()) / BASE_REM;
    let gap = snap((RING_GAP * zoom).max(1.0 / scale));
    let thickness = snap((RING_WIDTH * zoom).max(1.0 / scale));
    let mut path = PathBuilder::fill();
    add_offset_contour(&mut path, x0, x1, y0, y1, s, gap + thickness);
    add_offset_contour(&mut path, x0, x1, y0, y1, s, gap);
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint_square_focus_ring(bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let (x0, x1) = (
        snap(f32::from(bounds.left())),
        snap(f32::from(bounds.right())),
    );
    let (y0, y1) = (
        snap(f32::from(bounds.top())),
        snap(f32::from(bounds.bottom())),
    );
    let (w, h) = (x1 - x0, y1 - y0);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let zoom = f32::from(window.rem_size()) / BASE_REM;
    let gap = snap((RING_GAP * zoom).max(1.0 / scale));
    let thickness = snap((RING_WIDTH * zoom).max(1.0 / scale));
    let expand = gap + thickness;
    let radius = snap((3.0 * zoom) + gap);
    window.paint_quad(PaintQuad {
        bounds: Bounds::new(
            point(px(x0 - expand), px(y0 - expand)),
            size(px(w + expand * 2.0), px(h + expand * 2.0)),
        ),
        corner_radii: Corners::all(px(radius)),
        background: gpui::transparent_black().into(),
        border_widths: Edges::all(px(thickness)),
        border_color: color,
        border_style: BorderStyle::Solid,
    });
}

impl Styled for ButtonFrame {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for ButtonFrame {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for ButtonFrame {}

impl ParentElement for ButtonFrame {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

struct FocusBind(Interactivity);

impl InteractiveElement for FocusBind {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.0
    }
}

impl Element for ButtonFrame {
    type RequestLayoutState = ButtonLayoutState;
    type PrepaintState = ButtonPrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        self.interactivity.source_location()
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if let Some(spec) = &mut self.slant
            && !spec.padded
        {
            spec.padded = true;
            let rem = window.rem_size();
            let height =
                resolved_height_css(&self.interactivity.base_style, spec.default_height, rem);
            let extra = zpx(slant_pad(height));
            add_rems(&mut self.interactivity.base_style.padding.left, extra, rem);
            add_rems(&mut self.interactivity.base_style.padding.right, extra, rem);
        }
        if let Some(spec) = &mut self.square
            && !spec.applied
        {
            spec.applied = true;
            let t = tokens(cx);
            if spec.accent {
                if spec.inert {
                    self.interactivity.base_style.background =
                        Some(theme::disabled_fill(&t).into());
                    self.interactivity.base_style.border_color = Some(gpui::transparent_black());
                    self.interactivity.base_style.text.color = Some(faded_ink(&t));
                    self.interactivity.base_style.mouse_cursor = None;
                } else {
                    self.interactivity.base_style.background = Some(t.accent.into());
                    self.interactivity.base_style.border_color = Some(t.accent);
                    self.interactivity.base_style.text.color = Some(t.accent_ink);
                    self.interactivity.base_style.mouse_cursor = Some(CursorStyle::PointingHand);
                }
            } else if spec.inert {
                self.interactivity.base_style.opacity = Some(0.5);
                self.interactivity.base_style.mouse_cursor = None;
            } else {
                self.interactivity.base_style.mouse_cursor = Some(CursorStyle::PointingHand);
            }
            if !spec.inert {
                let mut bound = FocusBind(std::mem::take(&mut self.interactivity))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_mouse_down(MouseButton::Right, |_, window, cx| {
                        window.prevent_default();
                        crate::popover::allow_context_menu(cx);
                    });
                if let Some(hover) = spec.hover_bg {
                    bound = bound
                        .hover(move |s| s.bg(hover))
                        .focus_visible(move |s| s.bg(hover));
                }
                self.interactivity = bound.0;
            }
        }
        let mut child_layout_ids = Vec::with_capacity(self.children.len());
        let layout_id = self.interactivity.request_layout(
            global_id,
            inspector_id,
            window,
            cx,
            |style, window, cx| {
                window.with_text_style(style.text_style().cloned(), |window| {
                    child_layout_ids = self
                        .children
                        .iter_mut()
                        .map(|child| child.request_layout(window, cx))
                        .collect();
                    window.request_layout(style, child_layout_ids.iter().copied(), cx)
                })
            },
        );
        (layout_id, ButtonLayoutState { child_layout_ids })
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let focus = match &self.slant {
            Some(spec) if !spec.inert => {
                let mut auto = false;
                let handle = match &spec.focus_handle {
                    Some(handle) => Some(handle.clone()),
                    None if spec.tab_stop => {
                        auto = true;
                        window.with_optional_element_state::<SlantState, _>(
                            global_id,
                            |state, _| {
                                let mut state = state.map(Option::unwrap_or_default);
                                let handle = state.as_mut().map(|s| {
                                    s.focus
                                        .get_or_insert_with(|| {
                                            cx.focus_handle().tab_index(0).tab_stop(true)
                                        })
                                        .clone()
                                });
                                (handle, state)
                            },
                        )
                    }
                    None => None,
                };
                if let Some(handle) = &handle {
                    let bound =
                        FocusBind(std::mem::take(&mut self.interactivity)).track_focus(handle);
                    self.interactivity = if auto {
                        ensure_keys(cx);
                        register_auto_focus(handle, cx);
                        bound.key_context(KEY_CONTEXT).0
                    } else {
                        bound.0
                    };
                }
                handle
            }
            _ => match &self.square {
                Some(spec) if spec.tab_stop && !spec.inert && spec.focus_handle.is_none() => {
                    let handle = window.with_optional_element_state::<SlantState, _>(
                        global_id,
                        |state, _| {
                            let mut state = state.map(Option::unwrap_or_default);
                            let handle = state.as_mut().map(|s| {
                                s.focus
                                    .get_or_insert_with(|| {
                                        cx.focus_handle().tab_index(0).tab_stop(true)
                                    })
                                    .clone()
                            });
                            (handle, state)
                        },
                    );
                    if let Some(handle) = &handle {
                        ensure_keys(cx);
                        register_auto_focus(handle, cx);
                        self.interactivity = FocusBind(std::mem::take(&mut self.interactivity))
                            .track_focus(handle)
                            .key_context(KEY_CONTEXT)
                            .0;
                    }
                    handle
                }
                _ => None,
            },
        };

        let content_size = if request_layout.child_layout_ids.is_empty() {
            bounds.size
        } else {
            let mut child_min = point(Pixels::MAX, Pixels::MAX);
            let mut child_max = Point::default();
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());
            }
            (child_max - child_min).into()
        };

        let hitbox = self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |style, scroll_offset, hitbox, window, cx| {
                if style.display == Display::None {
                    return hitbox;
                }
                window.with_element_offset(scroll_offset, |window| {
                    for child in &mut self.children {
                        child.prepaint(window, cx);
                    }
                });
                hitbox
            },
        );
        ButtonPrepaintState { hitbox, focus }
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let hitbox = prepaint.hitbox.as_ref();
        if let Some(spec) = self.slant.clone() {
            let (hovered_cell, pressed_cell) =
                window.with_optional_element_state::<SlantState, _>(global_id, |state, _| {
                    let state = state.map(Option::unwrap_or_default);
                    let cells = state
                        .as_ref()
                        .map(|s| (s.hovered.clone(), s.pressed.clone()))
                        .unwrap_or_default();
                    (cells, state)
                });
            let visible = self.interactivity.base_style.visibility != Some(Visibility::Hidden);
            if spec.inert {
                pressed_cell.set(false);
            }
            let hovered = !spec.inert
                && !cx.has_active_drag()
                && !window.last_input_was_touch()
                && hitbox.is_some_and(|h| h.is_hovered(window));
            hovered_cell.set(hovered);
            let pressed = hovered && pressed_cell.get();
            let focused = !spec.inert
                && prepaint
                    .focus
                    .as_ref()
                    .is_some_and(|h| h.is_focused(window))
                && (spec.focus_always || window.last_input_was_keyboard());
            let t = tokens(cx);
            if visible {
                let alpha = self.interactivity.base_style.opacity.unwrap_or(1.0);
                let fill = fill_color(&t, spec.tone, spec.inert, pressed, hovered).opacity(alpha);
                let text = self
                    .interactivity
                    .base_style
                    .text
                    .color
                    .unwrap_or(t.accent_ink);
                let slant = paint_parallelogram(bounds, fill, window);
                if let Some(border) = border_color(&t, spec.tone, spec.inert) {
                    paint_slanted_border(bounds, border.opacity(alpha), window);
                }
                let ring = focused.then(|| {
                    let base = match spec.tone {
                        SlantTone::Accent => theme::focus_ring(&t),
                        SlantTone::Ship => theme::ship_focus_ring(&t),
                    };
                    let color = base.opacity(alpha);
                    paint_focus_ring(bounds, color, window);
                    color
                });
                crate::track::record_slant(
                    crate::track::PaintedSlant {
                        bounds,
                        slant,
                        fill,
                        text,
                        focused,
                        ring,
                    },
                    window,
                    cx,
                );
            }
            self.interactivity.paint(
                global_id,
                inspector_id,
                bounds,
                hitbox,
                window,
                cx,
                |style, window, cx| {
                    if style.display == Display::None {
                        return;
                    }
                    for child in &mut self.children {
                        child.paint(window, cx);
                    }
                },
            );
            if !spec.inert
                && let Some(hitbox) = prepaint.hitbox.clone()
            {
                let view = window.current_view();
                let h_box = hitbox.clone();
                let h_cell = hovered_cell.clone();
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let now = h_box.is_hovered(window);
                        if now != h_cell.get() {
                            h_cell.set(now);
                            cx.notify(view);
                        }
                    }
                });
                let d_box = hitbox.clone();
                let d_cell = pressed_cell.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && d_box.is_hovered(window)
                        && !d_cell.get()
                    {
                        d_cell.set(true);
                        cx.notify(view);
                    }
                });
                let u_cell = pressed_cell;
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && u_cell.replace(false) {
                        cx.notify(view);
                    }
                });
            }
            return;
        }

        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            hitbox,
            window,
            cx,
            |style, window, cx| {
                if style.display == Display::None {
                    return;
                }
                for child in &mut self.children {
                    child.paint(window, cx);
                }
            },
        );
        if let Some(spec) = &self.square
            && spec.accent
            && !spec.inert
            && self.interactivity.base_style.visibility != Some(Visibility::Hidden)
        {
            let focus_handle = spec.focus_handle.as_ref().or(prepaint.focus.as_ref());
            let focused = focus_handle.is_some_and(|h| h.is_focused(window))
                && window.last_input_was_keyboard();
            if focused {
                let t = tokens(cx);
                let alpha = self.interactivity.base_style.opacity.unwrap_or(1.0);
                let color = theme::focus_ring(&t).opacity(alpha);
                paint_square_focus_ring(bounds, color, window);
                crate::track::record_focus_ring(
                    crate::track::PaintedFocusRing { bounds, color },
                    window,
                    cx,
                );
            }
        }
    }
}
