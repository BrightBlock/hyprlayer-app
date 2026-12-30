//! `Dialog` takes a named size, never a width (ADR-0006 "The Dialog API"), plus `Modal` and
//! `DialogFooter` helpers.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseMoveEvent, ParentElement, PlatformInput, Rems, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled, Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::dialog::{Dialog, DialogEntrance, DialogId};

use crate::button::{ButtonFrame, Variant, button};
use crate::icon::{Key, Size as IconSize, icon};
use crate::keys;
use crate::scale::zpx;
use crate::theme::{Ground, tokens};
use crate::track::tracked;
use crate::type_scale::{Type, Typed};

pub type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Sm,
    Md,
    Lg,
    Xl,
    X2,
    X3,
    X4,
}

impl Size {
    /// Tailwind's `max-w-sm`…`max-w-4xl` at a 16px root.
    pub fn width(self) -> Rems {
        zpx(match self {
            Self::Sm => 384.0,
            Self::Md => 448.0,
            Self::Lg => 512.0,
            Self::Xl => 576.0,
            Self::X2 => 672.0,
            Self::X3 => 768.0,
            Self::X4 => 896.0,
        })
    }
}

/// Opens a dialog, as `WindowExt::open_dialog` does, and counts it for `PopupsUnderModals`:
/// gpui-component keeps its dialog stack private, so a dialog opened over another is seen only here.
pub fn open(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
) -> DialogId {
    crate::popover::note_dialog_opened(cx);
    crate::popover::focus_under_popup(window, cx);
    let container: Rc<RefCell<Option<FocusHandle>>> = Rc::default();
    let first = Rc::new(Cell::new(true));
    let watch = container.clone();
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        let dialog = build(dialog, window, cx);
        if first.replace(false) {
            let watch = watch.clone();
            window.defer(cx, move |window, cx| {
                let Some(container) = watch.borrow().clone() else {
                    return;
                };
                if !container.is_focused(window) {
                    return;
                }
                window.defer(cx, move |window, cx| {
                    skip_initial_slant_focus(&container, window, cx);
                });
            });
        }
        dialog
    });
    *container.borrow_mut() = window.focused(cx);
    window.on_next_frame(|window, _| window.on_next_frame(cancel_waiting_tooltip));
    id
}

fn skip_initial_slant_focus(container: &FocusHandle, window: &mut Window, cx: &mut App) {
    let mut visited = Vec::new();
    while let Some(focused) = window.focused(cx) {
        if !container.contains_focused(window, cx) || !crate::slanted::is_auto_focus(&focused, cx) {
            return;
        }
        if visited.contains(&focused) {
            container.focus(window, cx);
            return;
        }
        visited.push(focused);
        window.focus_next(cx);
        while !container.contains_focused(window, cx) {
            let cur = window.focused(cx);
            if cur.as_ref().is_none_or(|h| visited.contains(h)) {
                container.focus(window, cx);
                return;
            }
            if let Some(h) = cur {
                visited.push(h);
            }
            window.focus_next(cx);
        }
    }
}

// WHY: gpui keeps a tooltip waiting through a click and shows it over whatever opened, until a move
// finds its element covered.
fn cancel_waiting_tooltip(window: &mut Window, cx: &mut App) {
    if window.last_input_was_keyboard() {
        return;
    }
    let still = MouseMoveEvent {
        position: window.mouse_position(),
        pressed_button: None,
        modifiers: window.modifiers(),
    };
    window.dispatch_event(PlatformInput::MouseMove(still), cx);
}

/// `Dialog::w` takes `Pixels`, so the zoom is resolved here; Root's layer sits outside `text-body`.
/// `on_ok` returns `false` so Enter in an input never closes it. Fade opens in place, as
/// `dialog-in` does; the default slides down from the window top.
pub fn sized(dialog: Dialog, size: Size, window: &Window) -> Dialog {
    dialog
        .w(size.width() * window.rem_size())
        .centered()
        .entrance(DialogEntrance::Fade)
        .on_ok(|_, _, _| false)
        .typed(Type::Body)
}

/// `Dialog`'s `text-body font-semibold` title; gpui-component's own is 16px.
pub fn title(text: impl Into<SharedString>) -> Div {
    div()
        .typed(Type::Body)
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

/// Right-aligned dialog footer row (`w-full flex justify-end gap-2`).
pub fn footer(cancel: impl IntoElement, action: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex()
        .justify_end()
        .gap(zpx(8.0))
        .child(cancel)
        .child(action)
}

/// `ConfirmDialog` footer: Cancel (`Variant::Subtle`) then a tracked committing action.
pub fn confirm_footer(
    cancel: impl Fn(&mut Window, &mut App) + 'static,
    confirm_id: &'static str,
    confirm: &'static str,
    variant: Variant,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    footer(
        button(
            "dialog-cancel",
            "Cancel",
            Variant::Subtle,
            Ground::Panel,
            cx,
        )
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM)
        .on_click(move |_, w, cx| cancel(w, cx)),
        tracked(
            confirm_id,
            button(confirm_id, confirm, variant, Ground::Panel, cx)
                .typed(Type::Body)
                .font_weight(FontWeight::MEDIUM)
                .on_click(move |_, w, cx| on_confirm(w, cx)),
        ),
    )
}

#[derive(Clone)]
pub struct Buttons {
    handles: Rc<[FocusHandle]>,
    begun: Rc<Cell<bool>>,
    bound: Rc<RefCell<BTreeSet<usize>>>,
}

impl Buttons {
    pub fn new(count: usize, cx: &App) -> Self {
        Self {
            handles: (0..count)
                .map(|ix| cx.focus_handle().tab_index(ix as isize).tab_stop(true))
                .collect(),
            begun: Rc::default(),
            bound: Rc::default(),
        }
    }

    pub fn begin(&self, first: Option<usize>, window: &mut Window, cx: &mut App) {
        self.bound.borrow_mut().clear();
        if let Some(first) = first.filter(|_| !self.begun.replace(first.is_some())) {
            self.focus(first, window, cx);
        }
    }

    pub fn focus(&self, ix: usize, window: &mut Window, cx: &mut App) {
        self.handles[ix].focus(window, cx);
    }

    pub fn chosen(&self, window: &Window) -> Option<usize> {
        self.handles.iter().position(|h| h.is_focused(window))
    }

    pub fn bind(
        &self,
        ix: usize,
        button: Stateful<Div>,
        variant: Variant,
        cx: &App,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        self.bound.borrow_mut().insert(ix);
        button
            .track_focus(&self.handles[ix])
            .focus(move |s| match variant {
                Variant::Subtle | Variant::Ghost => s.bg(t.panel_2).border_color(t.accent),
                Variant::Primary | Variant::Accent => s.bg(t.accent_hover),
                Variant::Danger => s.bg(t.bad.blend(t.ink.opacity(0.25))),
            })
    }

    pub fn bind_button(
        &self,
        ix: usize,
        button: ButtonFrame,
        variant: Variant,
        cx: &App,
    ) -> ButtonFrame {
        self.bound.borrow_mut().insert(ix);
        if button.is_slanted() {
            return button.with_focus(&self.handles[ix], true);
        }
        let t = tokens(cx);
        button
            .track_focus(&self.handles[ix])
            .focus(move |s| match variant {
                Variant::Subtle | Variant::Ghost => s.bg(t.panel_2).border_color(t.accent),
                Variant::Primary | Variant::Accent => s.bg(t.accent_hover),
                Variant::Danger => s.bg(t.bad.blend(t.ink.opacity(0.25))),
            })
    }

    pub fn arrows(&self, el: Div) -> Div {
        let buttons = self.clone();
        el.capture_key_up(|e, _, cx| keys::released(e, cx))
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                let bound = buttons.bound.borrow();
                let n = bound.len();
                let at = buttons
                    .chosen(window)
                    .and_then(|at| bound.iter().position(|ix| *ix == at));
                let to = match (e.keystroke.key.as_str(), at) {
                    ("right" | "down", Some(at)) => (at + 1) % n,
                    ("left" | "up", Some(at)) => (at + n - 1) % n,
                    _ => return,
                };
                let to = bound.iter().nth(to).copied();
                drop(bound);
                if let Some(to) = to {
                    buttons.handles[to].focus(window, cx);
                }
                cx.stop_propagation();
            })
    }
}

pub struct Ask {
    pub title: &'static str,
    pub detail: &'static str,
    pub cancel: (&'static str, &'static str),
    pub confirm: (&'static str, &'static str),
}

pub fn ask(
    ask: Ask,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let buttons = Buttons::new(2, cx);
    let confirm = Rc::new(move |window: &mut Window, cx: &mut App| {
        window.close_dialog(cx);
        on_confirm(window, cx);
    });
    open(window, cx, move |dialog, window, cx| {
        buttons.begin(Some(1), window, cx);
        let (enter, click) = (confirm.clone(), confirm.clone());
        let chosen = buttons.clone();
        let small = |ix: usize, (id, label): (&'static str, &'static str), variant: Variant| {
            buttons.bind_button(
                ix,
                button(id, label, variant, Ground::Panel, cx),
                variant,
                cx,
            )
        };
        sized(dialog, Size::Sm, window)
            .close_button(false)
            .on_ok(move |_, window, cx| {
                match chosen.chosen(window) {
                    _ if !keys::once(cx) => {}
                    Some(1) => enter(window, cx),
                    _ => window.close_dialog(cx),
                }
                false
            })
            .title(title(ask.title))
            .child(
                div()
                    .typed(Type::Body)
                    .text_color(tokens(cx).ink_dim)
                    .child(ask.detail),
            )
            .footer(
                buttons.arrows(footer(
                    tracked(
                        ask.cancel.0,
                        small(0, ask.cancel, Variant::Subtle)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                    tracked(
                        ask.confirm.0,
                        small(1, ask.confirm, Variant::Danger)
                            .on_click(move |_, window, cx| click(window, cx)),
                    ),
                )),
            )
    });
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
        let close_btn = close.clone().filter(|_| m.closable).map(|close| {
            let close_id: SharedString = format!("{}-close", m.id).into();
            tracked(
                close_id.clone(),
                div()
                    .id(ElementId::Name(close_id))
                    .relative()
                    .size(zpx(24.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(3.0))
                    .text_color(t.ink_dim)
                    .child(icon(Key::Close, IconSize::Sm))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .on_click(move |e, w, cx| close(e, w, cx)),
            )
            .into_any_element()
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
            .children(close_btn)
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
