//! The settings controls (`components/ui.tsx`'s `Card`, `SettingRow`, `Switch`, `DropdownSelect`,
//! `SegmentedControl`, `NumberField`), each tracked under its id so the drive bridge can click it.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, canvas, deferred, div, Anchor, AnyElement, App, AppContext as _, Bounds, Context,
    Div, Edges, ElementId, Entity, EventEmitter, Focusable as _, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use hyprlayer_ui::scale::{zpx, BASE_REM};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, Tracker};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::error::UiError;

pub type Pick = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type Click = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn pick(f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Pick {
    Rc::new(f)
}

pub fn click(f: impl Fn(&mut Window, &mut App) + 'static) -> Click {
    Rc::new(f)
}

/// `Card`: spacing between its parts belongs to them, as in Tauri.
pub fn card(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_col()
        .p(zpx(16.0))
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
}

pub fn card_title(title: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .typed(Type::Title)
        .text_color(tokens(cx).ink)
        .child(title.into())
}

/// `SettingsNav`'s group heading: the label token in bold ink, uppercased, with the first group's
/// shorter top padding (the rest sit under a divider).
pub fn nav_group_heading(id: impl Into<SharedString>, label: &str, first: bool, cx: &App) -> Div {
    tracked(
        id,
        div()
            .relative()
            .px(zpx(10.0))
            .pt(zpx(if first { 14.0 } else { 16.0 }))
            .pb(zpx(6.0))
            .typed(Type::Label)
            .font_weight(gpui::FontWeight::BOLD)
            .text_color(tokens(cx).ink)
            .child(label.to_uppercase()),
    )
}

/// `SettingsCard`'s header: title, its description, then the body's `pt-3`.
pub fn card_head(title: impl Into<SharedString>, description: Option<&str>, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(zpx(4.0))
        .pb(zpx(12.0))
        .child(card_title(title, cx))
        .when_some(description.map(str::to_string), |el, d| {
            el.child(card_desc(d, cx))
        })
}

/// `SETTINGS_CARD_DESCRIPTION`.
pub fn card_desc(text: impl Into<SharedString>, cx: &App) -> Div {
    copy(text, cx).line_height(gpui::relative(1.65))
}

/// Dim copy, only where it states a rule the title can't (`feedback_no_ui_subtext`).
pub fn copy(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .typed(Type::Ui)
        .text_color(tokens(cx).ink_dim)
        .child(text.into())
}

/// `divide-y divide-edge/50`: a rule between the rows present, none outside them.
pub fn rows(items: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    divided(items, tokens(cx).edge.opacity(0.5))
}

pub fn divided(items: impl IntoIterator<Item = AnyElement>, rule: Hsla) -> Div {
    div()
        .flex()
        .flex_col()
        .children(items.into_iter().enumerate().map(|(i, el)| {
            div()
                .when(i > 0, |d| d.border_t_1().border_color(rule))
                .child(el)
        }))
}

pub fn row(
    title: impl Into<SharedString>,
    detail: Option<&str>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    let detail = detail.map(|d| copy(d.to_string(), cx).into_any_element());
    row_with(title, detail, control, cx)
}

/// `SettingRow` whose detail is more than a line of copy.
pub fn row_with(
    title: impl Into<SharedString>,
    detail: Option<AnyElement>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let detailed = detail.is_some();
    div()
        .flex()
        .map(|row| match detailed {
            true => row.items_start(),
            false => row.items_center(),
        })
        .justify_between()
        .gap(zpx(16.0))
        .py(zpx(14.0))
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(zpx(2.0))
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child(title.into()),
                )
                .children(detail),
        )
        .child(
            div()
                .flex_none()
                .when(detailed, |control| control.pt(zpx(2.0)))
                .child(control),
        )
}

pub fn note(text: impl Into<SharedString>, bad: bool, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .typed(Type::Ui)
        .text_color(if bad { t.bad_ink } else { t.ink_dim })
        .child(text.into())
}

/// `ErrorNote`: the message, its remedy, and a Dismiss button tracked as `id:dismiss`.
pub fn error_note(id: &str, error: &UiError, dismiss: Option<Click>, cx: &App) -> Div {
    match dismiss {
        Some(dismiss) => {
            let close = dismiss_error(format!("{id}:dismiss").into(), dismiss, cx);
            error_note_with(id, error, close, cx)
        }
        None => error_body(id, error, false, cx),
    }
}

/// `error_note` around a Dismiss the caller made, for a dialog whose Tab order reaches it.
pub fn error_note_with(id: &str, error: &UiError, dismiss: Stateful<Div>, cx: &App) -> Div {
    error_body(id, error, true, cx).child(dismiss)
}

fn error_body(id: &str, error: &UiError, dismissable: bool, cx: &App) -> Div {
    let t = tokens(cx);
    tracked(
        id.to_string(),
        div()
            .relative()
            .p(zpx(12.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.bad.opacity(0.3))
            .bg(t.bad.opacity(0.1))
            .typed(Type::Body)
            .child(
                div()
                    .text_color(t.bad)
                    .when(dismissable, |el| el.pr(zpx(20.0)))
                    .child(collapsed(&error.message)),
            )
            .when_some(error.remedy.as_deref(), |el, remedy| {
                el.child(
                    div()
                        .mt(zpx(4.0))
                        .text_color(t.ink_dim)
                        .child(collapsed(remedy)),
                )
            }),
    )
}

/// The "Dismiss error" × in a bad note's top-right corner; its note pads its text clear of it.
pub fn dismiss_error(id: SharedString, dismiss: Click, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .absolute()
            .top(zpx(6.0))
            .right(zpx(6.0))
            .size(zpx(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .text_color(t.bad.opacity(0.7))
            .cursor_pointer()
            .hover(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
            .child(icon(Key::Close, Size::Xs))
            .on_click(move |_, window, cx| dismiss(window, cx)),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
    Dim,
    Accent,
}

/// `Badge`: a filled tag tinted by its tone.
pub fn badge(text: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let t = tokens(cx);
    let (bg, ink) = match tone {
        Tone::Ok => (t.ok.opacity(0.15), t.ok),
        Tone::Warn => (t.warn.opacity(0.15), t.warn_ink),
        Tone::Bad => (t.bad.opacity(0.15), t.bad),
        Tone::Dim => (t.edge.opacity(0.6), t.ink_dim),
        Tone::Accent => (t.panel_2, t.ink),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(zpx(6.0))
        .py(zpx(2.0))
        .rounded(zpx(3.0))
        .when(tone == Tone::Accent, |el| {
            el.border_1().border_color(t.edge)
        })
        .bg(bg)
        .typed(Type::Ui)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(ink)
        .child(text.into())
}

/// `Button`'s ghost variant; `disabled` drops the click.
pub fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    icon_label_button(id, None, label, disabled, on, cx)
}

/// `button` led by a small glyph, as `<Icon size="sm" /> Add models`.
pub fn icon_label_button(
    id: impl Into<SharedString>,
    key: Option<Key>,
    label: impl Into<SharedString>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .typed(Type::Body)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(t.ink)
            .when_some(key, |el, k| el.child(icon(k, Size::Sm)))
            .child(label.into())
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.6)))
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// `Button variant="primary"`; `busy` leads with a spinner and drops the click, as `disabled` does.
pub fn primary(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    busy: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.accent)
            .bg(t.accent)
            .typed(Type::Body)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(t.accent_ink)
            .when(busy, |el| {
                el.child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Loading, Size::Sm)),
                )
            })
            .child(label.into())
            .map(|el| {
                if disabled || busy {
                    el.opacity(0.5)
                } else {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.accent_hover))
                        .on_click(move |_, window, cx| on(window, cx))
                }
            }),
    )
}

/// `Field`: a dim label over its control.
pub fn labeled(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .mb(zpx(4.0))
                .typed(Type::Ui)
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(tokens(cx).ink_dim)
                .child(label.into()),
        )
        .child(control)
}

/// HTML's whitespace collapsing: a CLI's line breaks read as spaces, as the webview shows them.
fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `Button`'s `size="sm"`.
pub fn small(button: Stateful<Div>) -> Stateful<Div> {
    button
        .h(zpx(24.0))
        .px(zpx(8.0))
        .gap(zpx(6.0))
        .typed(Type::Ui)
        .font_weight(gpui::FontWeight::MEDIUM)
}

/// `IconButton` at the inline tier (24px), as the card rows use it.
pub fn icon_button(
    id: impl Into<SharedString>,
    key: Key,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .size(zpx(24.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .text_color(t.ink_dim)
            .child(icon(key, Size::Sm))
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

pub fn switch(
    id: impl Into<SharedString>,
    on: bool,
    disabled: bool,
    flip: Click,
    cx: &App,
) -> Stateful<Div> {
    let id = id.into();
    tracked(
        id.clone(),
        track(on, cx)
            .id(ElementId::Name(id))
            .relative()
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .on_click(move |_, window, cx| flip(window, cx))
            }),
    )
}

/// The switch's track and knob alone, for a row that toggles as a whole (`Toggle`'s `<label>`).
pub fn track(on: bool, cx: &App) -> Div {
    let t = tokens(cx);
    // `--color-track`: ink-dim over the panel, lighter on a light theme.
    let off = if gpui_component::Theme::global(cx).is_dark() {
        0.55
    } else {
        0.267
    };
    div()
        .flex_none()
        .w(zpx(34.0))
        .h(zpx(18.0))
        .p(zpx(3.0))
        .flex()
        .when(on, |el| el.justify_end())
        .rounded_full()
        .bg(if on {
            t.accent
        } else {
            t.panel.blend(t.ink_dim.opacity(off))
        })
        .child(div().size(zpx(12.0)).rounded_full().bg(t.accent_ink))
}

/// `SegmentedControl`'s default variant: one tracked `id:value` per option.
pub fn segmented(id: &str, options: &[(&str, &str)], value: &str, on: Pick, cx: &App) -> Div {
    let options: Vec<(&str, &str, bool)> = options.iter().map(|(v, l)| (*v, *l, false)).collect();
    segmented_with(id, &options, value, on, cx)
}

/// `segmented` whose `(value, label, disabled)` options may be disabled: dimmed and deaf to clicks.
pub fn segmented_with(
    id: &str,
    options: &[(&str, &str, bool)],
    value: &str,
    on: Pick,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .p(zpx(2.0))
        .rounded(zpx(3.0))
        .bg(t.panel_2)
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
                            .font_weight(gpui::FontWeight::SEMIBOLD)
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

/// `− value +  Reset`, ids `id:dec`, `id:inc`, `id:reset`.
pub fn stepper(
    id: &str,
    display: impl Into<SharedString>,
    (can_dec, can_inc, is_default): (bool, bool, bool),
    on: Pick,
    cx: &App,
) -> Div {
    let step = |which: &'static str, key: Key, enabled: bool| {
        let on = on.clone();
        icon_button(
            format!("{id}:{which}"),
            key,
            !enabled,
            click(move |window, cx| on(which, window, cx)),
            cx,
        )
    };
    let reset = on.clone();
    div()
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .child(step("dec", Key::Decrease, can_dec))
        .child(
            div()
                .w(zpx(48.0))
                .flex()
                .justify_center()
                .typed(Type::Ui)
                .text_color(tokens(cx).ink)
                .child(display.into()),
        )
        .child(step("inc", Key::Increase, can_inc))
        .child(div().ml(zpx(8.0)).child(small(button(
            format!("{id}:reset"),
            "Reset",
            is_default,
            click(move |window, cx| reset("reset", window, cx)),
            cx,
        ))))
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

/// `DropdownSelect`: opens below its trigger, or above when there is no room, at least its width, sharing its border (`feedback_subtle_blended_ui`).
/// The trigger is `id`, each option `id:value`; callers set its width, as Tauri's call sites do.
pub fn select(
    id: impl Into<SharedString>,
    value: &str,
    choices: Vec<Choice>,
    disabled: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> Stateful<Div> {
    let label = choices
        .iter()
        .find(|c| c.value == value)
        .map_or_else(|| value.to_string(), |c| c.label.clone());
    select_as(id, value, label, choices, disabled, menus, on, cx)
}

/// `select` whose trigger shows `label` rather than the chosen option's (`triggerLabel`).
#[allow(clippy::too_many_arguments)]
pub fn select_as(
    id: impl Into<SharedString>,
    value: &str,
    label: String,
    choices: Vec<Choice>,
    disabled: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id: SharedString = id.into();
    let open = !disabled && menus.read(cx).open.as_ref() == Some(&id);
    let trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
    let toggle = {
        let (menus, id, trigger_bounds) = (menus.clone(), id.clone(), trigger_bounds.clone());
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            let place = placement(trigger_bounds.get(), window);
            menus.update(cx, |m, cx| {
                m.open = (m.open.as_ref() != Some(&id)).then(|| id.clone());
                // A fresh offset per open, as each `DropdownSelect` mounts its own list.
                (m.place, m.scroll) = (place, ScrollHandle::new());
                m.reveal.set(m.open.is_some());
                cx.notify();
            })
        }
    };
    // `DropdownSelect`'s menu: a card 4px off the trigger, at least as wide, a check on the pick.
    let list = open.then(|| {
        // The pick's child index: each group heading is a child before its first row.
        let picked = choices
            .iter()
            .position(|c| c.value == value)
            .map(|i| i + choices[..=i].iter().filter(|c| c.group.is_some()).count());
        let headers = choices.iter().filter(|c| c.group.is_some()).count();
        let items: Vec<AnyElement> = choices
            .into_iter()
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
                        .text_color(match (c.disabled, selected) {
                            (true, _) => t.ink_dim.opacity(0.5),
                            (false, true) => t.ink,
                            (false, false) => t.ink_dim,
                        })
                        .when(!c.disabled, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                                .on_click(move |_, window, cx| {
                                    menus.update(cx, |m, cx| {
                                        m.open = None;
                                        cx.notify();
                                    });
                                    on(&v, window, cx);
                                })
                        })
                        .child(div().min_w_0().flex_1().truncate().child(c.label))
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
        // DropdownSelect's scrollIntoView runs while its maxHeight is still 0, so the pick lands on
        // top, as far as the list can scroll.
        if let Some(ix) = picked.filter(|_| m.reveal.replace(false)) {
            m.scroll.scroll_to_top_of_item(ix);
        }
        let scroll = m.scroll.clone();
        let (menus, trigger_bounds) = (menus.clone(), trigger_bounds.clone());
        let max_h = max_h.unwrap_or(len(288.0));
        let margin = len(8.0);
        // index.css's 8px track and 4px thumb, as the page's scrollbar draws them.
        let (track, thumb, inset) = (len(8.0), len(4.0), len(2.0));
        let bar = tall.then(|| {
            tracked(
                format!("{id}:scrollbar"),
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
        // The frame holds the border, so the list scrolls its last row clear of it, as a
        // scrollport inside a border does. `Popover`'s clamp keeps it 8px inside the window.
        let frame = tracked(
            format!("{id}:list"),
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
                        menus.update(cx, |m, cx| {
                            m.open = None;
                            cx.notify();
                        })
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
        .with_priority(100)
    });
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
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
                el.cursor_pointer().on_click(toggle).child(
                    canvas(
                        move |bounds, window, _| {
                            let visible = bounds.intersect(&window.content_mask().bounds);
                            trigger_bounds.set((!visible.is_empty()).then_some(visible));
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

/// A field committed on Enter, blur or an arrow step when its text differs from the saved value.
pub struct Committed(pub String);

pub struct Field {
    pub input: Entity<InputState>,
    saved: String,
    _events: Subscription,
}

impl EventEmitter<Committed> for Field {}

impl Field {
    pub fn new(
        saved: &str,
        placeholder: &str,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder.to_string())
                .masked(masked)
                .default_value(saved.to_string())
        });
        let events = cx.subscribe(&input, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit(cx);
            }
        });
        Self {
            input,
            saved: saved.to_string(),
            _events: events,
        }
    }

    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn commit(&self, cx: &mut Context<Self>) {
        if self.dirty(cx) {
            cx.emit(Committed(self.text(cx)));
        }
    }

    /// One arrow press from the draft, else the saved value, committed at once.
    fn step(&mut self, spin: Spin, way: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.input.focus_handle(cx).focus(window, cx);
        let number = |text: &str| text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
        let next = number(&self.text(cx))
            .or_else(|| number(&self.saved))
            .and_then(|from| spin.stepped(from, way));
        if let Some(next) = next {
            self.input
                .update(cx, |i, cx| i.set_value(next.to_string(), window, cx));
            self.commit(cx);
        }
    }

    /// The draft differs from the saved value.
    pub fn dirty(&self, cx: &App) -> bool {
        self.text(cx).trim() != self.saved.trim()
    }

    /// Follows a saved value that changed elsewhere, unless the user has a draft.
    pub fn sync(&mut self, saved: &str, window: &mut Window, cx: &mut Context<Self>) {
        if saved == self.saved {
            return;
        }
        let draft = self.dirty(cx);
        self.saved = saved.to_string();
        if !draft {
            let saved = saved.to_string();
            self.input
                .update(cx, |i, cx| i.set_value(saved, window, cx));
        }
    }

    /// After a failed commit: back to the saved value.
    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.saved.clone();
        self.input
            .update(cx, |i, cx| i.set_value(saved, window, cx));
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({ "saved": self.saved, "text": self.text(cx) })
    }
}

impl Render for Field {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().w_full().child(input(&self.input, window, cx))
    }
}

/// `TextInput`'s box over gpui-component's `Input`: focus is `focus:border-ink-dim/70`, never a ring (ADR-0006).
pub fn input(state: &Entity<InputState>, window: &Window, cx: &App) -> Input {
    let t = tokens(cx);
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    Input::new(state)
        .focus_bordered(false)
        .rounded(zpx(3.0))
        .bg(t.panel_2)
        .border_color(if focused {
            t.ink_dim.opacity(0.7)
        } else {
            t.edge
        })
        .px(zpx(10.0))
        .text_size(Type::Body.size())
}

/// `TextInput className="text-meta"` on its own: py-1.5 and a border around one Meta line.
pub fn meta_input(state: &Entity<InputState>, window: &Window, cx: &App) -> Input {
    let meta = Type::Meta.spec();
    // `Input::h` sizes only a multi-line input; the box's height is `Styled`'s.
    <Input as gpui::Styled>::h(
        input(state, window, cx).typed(Type::Meta),
        zpx(meta.size * meta.line_height + 14.0),
    )
}

/// A tracked wrapper so the bridge can focus a `Field` by id.
pub fn field(id: impl Into<SharedString>, field: &Entity<Field>, width: f32) -> Div {
    tracked(id, div().relative().w(zpx(width)).child(field.clone()))
}

/// A number field's bounds and arrow step, in the units its text shows.
#[derive(Clone, Copy)]
pub struct Spin {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    /// Only whole numbers are stored, so a fractional draft steps to its neighbour.
    pub whole: bool,
}

impl Spin {
    pub fn holds(self, n: f64) -> bool {
        (self.min..=self.max).contains(&n)
    }

    /// `from` moved one step `way` (1 or -1) and stopped at the bounds; `None` unless that
    /// moves it that way, as HTML's `stepUp` and `stepDown` do.
    fn stepped(self, from: f64, way: f64) -> Option<f64> {
        let to = match self.whole && from.fract() != 0.0 {
            true if way > 0.0 => from.ceil(),
            true => from.floor(),
            false => from + way * self.step,
        };
        // Rounded to millionths so repeated cents don't drift.
        let next = ((to * 1e6).round() / 1e6).clamp(self.min, self.max);
        ((next - from) * way > 0.0).then_some(next)
    }
}

/// `NumberField`: 96px, or 140 when `wide`. The halves of the spinner glyph and the Up/Down keys
/// step the value.
pub fn number(
    id: impl Into<SharedString>,
    field: &Entity<Field>,
    spin: Spin,
    wide: bool,
    cx: &App,
) -> Div {
    let id = id.into();
    let t = tokens(cx);
    let width = if wide { 140.0 } else { 96.0 };
    let step = |way: f64| {
        let field = field.clone();
        move |window: &mut Window, cx: &mut App| {
            field.update(cx, |f, cx| f.step(spin, way, window, cx))
        }
    };
    let arrow = |name: &str, way: f64| {
        let id = SharedString::from(format!("{id}:{name}"));
        let press = step(way);
        tracked(
            id.clone(),
            div()
                .id(id)
                .relative()
                .flex_1()
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| press(window, cx)),
        )
    };
    let arrows = div()
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .flex_col()
        .child(arrow("up", 1.0))
        .child(arrow("down", -1.0));
    let (up, down) = (step(1.0), step(-1.0));
    self::field(id.clone(), field, width)
        .capture_action(move |_: &MoveUp, window, cx| {
            cx.stop_propagation();
            up(window, cx)
        })
        .capture_action(move |_: &MoveDown, window, cx| {
            cx.stop_propagation();
            down(window, cx)
        })
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .px(zpx(8.0))
                .flex()
                .items_center()
                .text_color(t.ink_dim)
                .child(icon(Key::Stepper, Size::Xs))
                .child(arrows),
        )
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use hyprlayer_ui::theme::{self, Tokens};

    use super::*;

    struct SelectHost {
        menus: Entity<Menus>,
        value: String,
    }

    impl Render for SelectHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let host = cx.entity();
            let on = pick(move |v, _, cx| {
                let v = v.to_string();
                host.update(cx, |this, cx| {
                    this.value = v;
                    cx.notify();
                });
            });
            div().size_full().p(zpx(24.0)).child(
                select(
                    "demo-select",
                    &self.value,
                    vec![Choice::new("a", "Alpha"), Choice::new("b", "Beta")],
                    false,
                    &self.menus,
                    on,
                    cx,
                )
                .w(zpx(180.0)),
            )
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            Tracker::clear(cx);
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn select_opens_and_closes_without_tracker(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(theme::Mode::Dark, Tokens::dark(), cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| SelectHost {
            menus: cx.new(|_| Menus::default()),
            value: "a".into(),
        });
        draw(cx);
        let trigger = cx
            .read(|cx| Tracker::find(cx, "demo-select"))
            .expect("trigger painted in debug/test");

        // Clear Tracker before clicking so select_as must rely solely on its local anchor bounds.
        cx.update(|_, cx| Tracker::clear(cx));
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);

        let menus = host.read_with(cx, |h, _| h.menus.clone());
        let (open, has_placement, dump) = menus.read_with(cx, |m, cx| {
            (
                m.open.clone(),
                m.place.min_w.is_some() && m.place.max_h.is_some(),
                m.dump(cx),
            )
        });
        assert_eq!(open.as_deref(), Some("demo-select"));
        assert!(has_placement);
        assert_eq!(dump["open"], json!("demo-select"));
        assert!(dump["bounds"].is_array());

        // Clicking the trigger again with Tracker cleared toggles closed instead of reopening.
        cx.update(|_, cx| Tracker::clear(cx));
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        assert_eq!(menus.read_with(cx, |m, _| m.open.clone()), None);
    }
}
