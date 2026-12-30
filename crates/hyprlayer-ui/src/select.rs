//! `DropdownSelect`: opens below or above its trigger, at least as wide, with group headings and
//! a scrollable list.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, Bounds, Edges, ElementId, Entity, FocusHandle,
    InteractiveElement as _, IntoElement as _, KeyBinding, KeyDownEvent, MouseButton, NoAction,
    ParentElement as _, Pixels, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions, anchored, canvas,
    deferred, div,
};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use serde_json::{Value, json};

use crate::icon::{Key, Size, icon};
use crate::scale::{BASE_REM, zpx};
use crate::segmented::Pick;
use crate::theme::tokens;
use crate::track::{Tracker, tracked, tracked_with};
use crate::type_scale::{Type, Typed as _};

const CONTEXT: &str = "DropdownSelect";
const OPEN_CONTEXT: &str = "DropdownSelectOpen";

actions!(hyprlayer_select, [Close]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", NoAction, Some(CONTEXT)),
        KeyBinding::new("space", NoAction, Some(CONTEXT)),
        KeyBinding::new("enter", NoAction, Some(OPEN_CONTEXT)),
        KeyBinding::new("space", NoAction, Some(OPEN_CONTEXT)),
        KeyBinding::new("escape", Close, Some(OPEN_CONTEXT)),
    ]);
}

#[derive(Clone, Debug)]
pub struct Choice {
    pub value: String,
    pub label: String,
    /// Starts a labelled group, as an `<optgroup>`.
    pub group: Option<String>,
    pub disabled: bool,
}

impl Choice {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            group: None,
            disabled: false,
        }
    }

    pub fn group(self, group: impl Into<String>) -> Self {
        Self {
            group: Some(group.into()),
            ..self
        }
    }
}

/// Which dropdown is open, one at a time across the page, and where its list goes.
#[derive(Default)]
pub struct Menus {
    pub open: Option<SharedString>,
    active: Option<usize>,
    focus: Option<FocusHandle>,
    blur: Option<Subscription>,
    place: Placement,
    scroll: ScrollHandle,
    /// The list scrolls its pick into view once, on the first frame after it opens.
    reveal: Cell<bool>,
}

impl Menus {
    /// The open list's box and how far it scrolls.
    pub fn dump(&self, cx: &App) -> Value {
        let list = self
            .open
            .as_ref()
            .and_then(|id| Tracker::find(cx, &format!("{id}:list")));
        json!({
            "open": self.open,
            "bounds": list.map(|b| [b.left(), b.top(), b.right(), b.bottom()].map(f32::from)),
            "offset": -f32::from(self.scroll.offset().y),
            "max": f32::from(self.scroll.max_offset().y),
        })
    }
}

/// `DropdownSelect`'s placement, measured from the trigger when the list opens.
#[derive(Clone, Copy, Default)]
struct Placement {
    up: bool,
    max_h: Option<Pixels>,
    rem: Option<Pixels>,
    /// The trigger's border box, the list's `minWidth`.
    min_w: Option<Pixels>,
    /// `maxWidth: calc(100vw - 16px)`.
    max_w: Option<Pixels>,
}

/// `DropdownSelect`'s `GAP` and `MARGIN`: the list sits 4px off its trigger and 8px inside the window.
fn placement(trigger: Option<Bounds<Pixels>>, window: &Window) -> Placement {
    let Some(b) = trigger else {
        return Placement::default();
    };
    let (gap, margin) = (
        zpx(4.0).to_pixels(window.rem_size()),
        zpx(8.0).to_pixels(window.rem_size()),
    );
    // The tracker holds the trigger's padding box; its 1px border is outside it.
    let below = window.viewport_size().height - b.bottom() - gpui::px(1.0) - gap - margin;
    let above = b.top() - gpui::px(1.0) - gap - margin;
    let up = below < zpx(160.0).to_pixels(window.rem_size()) && above > below;
    let room = if up { above } else { below };
    let max_h = zpx(288.0)
        .to_pixels(window.rem_size())
        .min(room.max(zpx(120.0).to_pixels(window.rem_size())));
    Placement {
        up,
        max_h: Some(max_h),
        rem: Some(window.rem_size()),
        min_w: Some(b.size.width + gpui::px(2.0)),
        max_w: Some(window.viewport_size().width - margin * 2.0),
    }
}

/// `DropdownSelect`: opens below its trigger, or above when there is no room, at least its width.
/// The trigger is `id`, each option `id:value`; callers set its width.
pub fn select(
    id: impl Into<SharedString>,
    value: &str,
    choices: Vec<Choice>,
    disabled: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> Stateful<gpui::Div> {
    let label = choices
        .iter()
        .find(|c| c.value == value)
        .map_or_else(|| value.to_string(), |c| c.label.clone());
    select_with(id, value, label, choices, disabled, false, menus, on, cx)
}

pub fn select_always(
    id: impl Into<SharedString>,
    value: &str,
    choices: Vec<Choice>,
    disabled: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> Stateful<gpui::Div> {
    let label = choices
        .iter()
        .find(|c| c.value == value)
        .map_or_else(|| value.to_string(), |c| c.label.clone());
    select_with(id, value, label, choices, disabled, true, menus, on, cx)
}

fn child_index(choices: &[Choice], index: usize) -> usize {
    index
        + choices[..=index]
            .iter()
            .filter(|c| c.group.is_some())
            .count()
}

fn enabled_choices(choices: &[Choice]) -> Vec<usize> {
    choices
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (!c.disabled).then_some(i))
        .collect()
}

fn initial_active(choices: &[Choice], value: &str) -> Option<usize> {
    choices
        .iter()
        .position(|c| !c.disabled && c.value == value)
        .or_else(|| choices.iter().position(|c| !c.disabled))
}

fn open_menu(
    menus: &Entity<Menus>,
    id: &SharedString,
    active: Option<usize>,
    trigger_bounds: &Cell<Option<Bounds<Pixels>>>,
    window: &mut Window,
    cx: &mut App,
) {
    let place = placement(trigger_bounds.get(), window);
    let trigger_focus = active.and_then(|_| window.focused(cx));
    menus.update(cx, |m, cx| {
        m.open = Some(id.clone());
        m.active = active;
        m.focus = trigger_focus.clone();
        m.blur = trigger_focus.as_ref().map(|focus| {
            cx.on_blur(focus, window, |m, _, cx| {
                m.open = None;
                m.active = None;
                m.focus = None;
                m.blur = None;
                cx.notify();
            })
        });
        (m.place, m.scroll) = (place, ScrollHandle::new());
        m.reveal.set(true);
        cx.notify();
    });
    crate::popover::close_under_modal(
        menus,
        |m, _| {
            m.open = None;
            m.active = None;
            m.focus = None;
            m.blur = None;
        },
        cx,
    );
}

fn close_menu(menus: &Entity<Menus>, cx: &mut App) {
    menus.update(cx, |m, cx| {
        m.open = None;
        m.active = None;
        m.focus = None;
        m.blur = None;
        cx.notify();
    });
}

/// `select` whose trigger shows `label` rather than the chosen option's (`triggerLabel`).
#[expect(clippy::too_many_arguments)]
pub fn select_as(
    id: impl Into<SharedString>,
    value: &str,
    label: String,
    choices: Vec<Choice>,
    disabled: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> Stateful<gpui::Div> {
    select_with(id, value, label, choices, disabled, false, menus, on, cx)
}

#[expect(clippy::too_many_arguments)]
fn select_with(
    id: impl Into<SharedString>,
    value: &str,
    label: String,
    choices: Vec<Choice>,
    disabled: bool,
    fire_same: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> Stateful<gpui::Div> {
    let t = tokens(cx);
    let id: SharedString = id.into();
    let open = !disabled && menus.read(cx).open.as_ref() == Some(&id);
    let trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
    let choices = Rc::new(choices);
    let toggle = {
        let (menus, id, trigger_bounds) = (menus.clone(), id.clone(), trigger_bounds.clone());
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            if menus.read(cx).open.as_ref() == Some(&id) {
                close_menu(&menus, cx);
            } else {
                open_menu(&menus, &id, None, &trigger_bounds, window, cx);
            }
        }
    };
    let on_key = {
        let (menus, id, trigger_bounds, choices, on) = (
            menus.clone(),
            id.clone(),
            trigger_bounds.clone(),
            choices.clone(),
            on.clone(),
        );
        let current_value = value.to_string();
        move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
            let mods = &event.keystroke.modifiers;
            if mods.platform || mods.control || mods.alt {
                return;
            }
            let key = event.keystroke.key.as_str();
            let is_open = menus.read(cx).open.as_ref() == Some(&id);
            if !is_open {
                if !mods.shift && matches!(key, "enter" | "space" | "down") {
                    window.prevent_default();
                    cx.stop_propagation();
                    if event.is_held && matches!(key, "enter" | "space") {
                        return;
                    }
                    let active = initial_active(&choices, &current_value);
                    open_menu(&menus, &id, active, &trigger_bounds, window, cx);
                }
                return;
            }
            match key {
                "down" | "up" | "home" | "end" => {
                    window.prevent_default();
                    cx.stop_propagation();
                    let stops = enabled_choices(&choices);
                    if stops.is_empty() {
                        return;
                    }
                    let active = menus
                        .read(cx)
                        .active
                        .filter(|ix| stops.contains(ix))
                        .or_else(|| initial_active(&choices, &current_value))
                        .unwrap_or(stops[0]);
                    let from = stops.iter().position(|&ix| ix == active).unwrap_or(0);
                    if let Some(to) = crate::popover::roving_step(from, stops.len(), key) {
                        let next = stops[to];
                        let child = child_index(&choices, next);
                        menus.update(cx, |m, cx| {
                            m.active = Some(next);
                            match key {
                                "home" => m.scroll.set_offset(gpui::Point::default()),
                                "end" => m.scroll.scroll_to_bottom(),
                                _ => m.scroll.scroll_to_item(child),
                            }
                            cx.notify();
                        });
                    }
                }
                "enter" | "space" if !mods.shift => {
                    window.prevent_default();
                    cx.stop_propagation();
                    if event.is_held {
                        return;
                    }
                    let picked = menus
                        .read(cx)
                        .active
                        .filter(|&ix| choices.get(ix).is_some_and(|c| !c.disabled))
                        .or_else(|| initial_active(&choices, &current_value))
                        .and_then(|ix| choices.get(ix))
                        .map(|c| c.value.clone());
                    close_menu(&menus, cx);
                    if let Some(v) = picked
                        && (fire_same || v != current_value)
                    {
                        on(&v, window, cx);
                    }
                }
                "escape" => {
                    window.prevent_default();
                    cx.stop_propagation();
                    close_menu(&menus, cx);
                }
                "tab" => {
                    close_menu(&menus, cx);
                }
                _ => {}
            }
        }
    };
    let list = open.then(|| {
        // The pick's child index: each group heading is a child before its first row.
        let picked = choices
            .iter()
            .position(|c| c.value == value)
            .map(|i| child_index(&choices, i));
        let headers = choices.iter().filter(|c| c.group.is_some()).count();
        let active_ix = menus.read(cx).active;
        let items: Vec<AnyElement> = choices
            .iter()
            .enumerate()
            .flat_map(|(n, c)| {
                let header = c.group.as_ref().map(|group| {
                    div()
                        .px(zpx(10.0))
                        .pt(zpx(if n == 0 { 4.0 } else { 8.0 }))
                        .pb(zpx(4.0))
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child(group.to_uppercase())
                        .into_any_element()
                });
                let key: SharedString = format!("{id}:{}", c.value).into();
                let (on, menus, v) = (on.clone(), menus.clone(), c.value.clone());
                let selected = c.value == value;
                let active_row = !c.disabled && active_ix == Some(n);
                let row = tracked(
                    key.clone(),
                    div()
                        .id(ElementId::Name(key))
                        .relative()
                        .px(zpx(10.0))
                        .py(zpx(6.0))
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .rounded(zpx(3.0))
                        .typed(Type::Body)
                        .text_color(match (c.disabled, selected || active_row) {
                            (true, _) => t.ink_dim.opacity(0.5),
                            (false, true) => t.ink,
                            (false, false) => t.ink_dim,
                        })
                        .when(active_row, |el| el.bg(t.panel_2))
                        .when(!c.disabled, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .on_click(move |_, window, cx| {
                                    close_menu(&menus, cx);
                                    if fire_same || !selected {
                                        on(&v, window, cx);
                                    }
                                })
                        })
                        .child(div().min_w_0().flex_1().truncate().child(c.label.clone()))
                        .when(selected, |el| el.child(icon(Key::Check, Size::Sm))),
                )
                .into_any_element();
                header.into_iter().chain([row])
            })
            .collect();
        let m = menus.read(cx);
        let Placement {
            up,
            max_h,
            rem,
            min_w,
            max_w,
        } = m.place;
        let len = |v: f32| zpx(v).to_pixels(rem.unwrap_or(gpui::px(BASE_REM)));
        // Rows are 30px, group headings about 22; index.css's 8px scrollbar takes from the rows.
        let content = 10.0 + 30.0 * (items.len() - headers) as f32 + 22.0 * headers as f32;
        let tall = len(content) > max_h.unwrap_or(len(288.0));
        if let Some(ix) = picked.filter(|_| m.reveal.replace(false)) {
            m.scroll.scroll_to_top_of_item(ix);
        }
        let scroll = m.scroll.clone();
        let (menus, trigger_bounds) = (menus.clone(), trigger_bounds.clone());
        let max_h = max_h.unwrap_or(len(288.0));
        let margin = len(8.0);
        let (track, thumb, inset) = (len(8.0), len(4.0), len(2.0));
        let bar = tall.then(|| {
            tracked_with(
                || format!("{id}:scrollbar"),
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(track)
                    .child(
                        Scrollbar::vertical(&scroll)
                            .mode(ScrollbarMode::Always)
                            .styles(move |s| {
                                s.track(|s| s.bg(gpui::transparent_black()).width(track))
                                    .thumb(|s| {
                                        s.bg(t.panel_2).width(thumb).inset(inset).radius(track)
                                    })
                                    .thumb_hover(|s| s.bg(t.edge))
                                    .thumb_active(|s| s.bg(t.edge))
                            }),
                    ),
            )
        });
        let frame = tracked_with(
            || format!("{id}:list"),
            div()
                .relative()
                .when_some(min_w, |el, w| el.min_w(w))
                .when_some(max_w, |el, w| el.max_w(w))
                .occlude()
                .bg(t.panel)
                .border_1()
                .border_color(t.edge)
                .rounded(zpx(5.0))
                .shadow_lg()
                // A press on the trigger is its own toggle, which closes the list.
                .on_mouse_down_out(move |e, _, cx| {
                    let on_trigger = trigger_bounds
                        .get()
                        .is_some_and(|b| b.contains(&e.position));
                    if !on_trigger {
                        close_menu(&menus, cx);
                    }
                })
                .child(
                    div()
                        .id(ElementId::Name(format!("{id}:list").into()))
                        .whitespace_nowrap()
                        .max_h(max_h - gpui::px(2.0))
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .p(zpx(4.0))
                        .when(tall, |el| el.pr(zpx(12.0)))
                        .children(items),
                )
                .children(bar),
        );
        let corner = if up {
            Anchor::BottomLeft
        } else {
            Anchor::TopLeft
        };
        // The wrapper sits on the trigger's border box, 5px off the side the list opens on.
        deferred(
            div()
                .absolute()
                .left(zpx(-1.0))
                .map(|el| match up {
                    true => el.top(zpx(-5.0)),
                    false => el.top_full().mt(zpx(5.0)),
                })
                .child(
                    anchored()
                        .anchor(corner)
                        .snap_to_window_with_margin(Edges {
                            left: margin,
                            right: margin,
                            ..Edges::default()
                        })
                        .child(frame),
                ),
        )
        // gpui-base's POPUP_PRIORITY: dialogs defer at 10 and up, and a list in one must paint over it.
        .with_priority(crate::popover::FLOAT_LAYER)
    });
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id.clone()))
            .relative()
            .flex_none()
            .h(zpx(32.0))
            .px(zpx(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .rounded(zpx(3.0))
            .bg(t.panel_2)
            .typed(Type::Body)
            .text_color(t.ink)
            .when(disabled, |el| el.opacity(0.5))
            .child(div().truncate().child(label))
            .child(
                div()
                    .text_color(t.ink_dim)
                    .child(icon(Key::ChevronDown, Size::Xs)),
            )
            .when(!disabled, |el| {
                let (menus, id) = (menus.clone(), id.clone());
                el.cursor_pointer()
                    .tab_index(0)
                    .key_context(if open { OPEN_CONTEXT } else { CONTEXT })
                    .when(open, |el| {
                        let menus = menus.clone();
                        el.on_action(move |_: &Close, _, cx| {
                            close_menu(&menus, cx);
                        })
                    })
                    .focus_visible(move |s| s.border_color(t.ink_dim.opacity(0.7)))
                    .capture_key_down(on_key)
                    .on_click(toggle)
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let visible = bounds.intersect(&window.content_mask().bounds);
                                trigger_bounds.set((!visible.is_empty()).then_some(visible));
                                let blurred = {
                                    let m = menus.read(cx);
                                    m.open.as_ref() == Some(&id)
                                        && m.focus.as_ref().is_some_and(|f| !f.is_focused(window))
                                };
                                if blurred {
                                    let menus = menus.clone();
                                    window.defer(cx, move |_, cx| close_menu(&menus, cx));
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
            })
            .children(list),
    )
}
