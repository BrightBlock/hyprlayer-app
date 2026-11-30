//! The settings controls (`components/ui.tsx`'s `Card`, `SettingRow`, `Switch`, `DropdownSelect`,
//! `SegmentedControl`, `NumberField`), each tracked under its id so the drive bridge can click it.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    deferred, div, AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

pub type Pick = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type Click = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn pick(f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Pick {
    Rc::new(f)
}

pub fn click(f: impl Fn(&mut Window, &mut App) + 'static) -> Click {
    Rc::new(f)
}

pub fn card(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_col()
        .gap(zpx(10.0))
        .p(zpx(16.0))
        .rounded(zpx(8.0))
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

/// Dim copy, only where it states a rule the title can't (`feedback_no_ui_subtext`).
pub fn copy(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .typed(Type::UiSm)
        .text_color(tokens(cx).ink_dim)
        .child(text.into())
}

pub fn row(
    title: impl Into<SharedString>,
    detail: Option<&str>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(zpx(16.0))
        .py(zpx(8.0))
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
                .when_some(detail.map(str::to_string), |el, d| el.child(copy(d, cx))),
        )
        .child(div().flex_none().child(control))
}

pub fn note(text: impl Into<SharedString>, bad: bool, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .typed(Type::Ui)
        .text_color(if bad { t.bad_ink } else { t.ink_dim })
        .child(text.into())
}

pub fn badge(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .px(zpx(6.0))
        .h(zpx(18.0))
        .flex()
        .items_center()
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .typed(Type::Tag)
        .text_color(t.ink_dim)
        .child(text.into())
}

/// A bordered button that recedes into its surface; `disabled` drops the click.
pub fn button(
    id: impl Into<SharedString>,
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
            .h(zpx(28.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .typed(Type::Ui)
            .text_color(if disabled { t.ink_4 } else { t.ink })
            .child(label.into())
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2))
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
    let t = tokens(cx);
    let id = id.into();
    let track = if on { t.accent } else { t.edge };
    let knob = if on { t.accent_ink } else { t.ink_dim };
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .w(zpx(30.0))
            .h(zpx(18.0))
            .p(zpx(2.0))
            .flex()
            .when(on, |el| el.justify_end())
            .rounded_full()
            .bg(track)
            .when(disabled, |el| el.opacity(0.5))
            .child(div().size(zpx(14.0)).rounded_full().bg(knob))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .on_click(move |_, window, cx| flip(window, cx))
            }),
    )
}

/// `SegmentedControl`: one tracked `id:value` per option.
pub fn segmented(id: &str, options: &[(&str, &str)], value: &str, on: Pick, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .p(zpx(2.0))
        .gap(zpx(2.0))
        .rounded(zpx(4.0))
        .border_1()
        .border_color(t.edge)
        .children(options.iter().map(|(v, label)| {
            let selected = *v == value;
            let (on, v) = (on.clone(), v.to_string());
            let key: SharedString = format!("{id}:{v}").into();
            tracked(
                key.clone(),
                div()
                    .id(ElementId::Name(key))
                    .relative()
                    .h(zpx(22.0))
                    .px(zpx(10.0))
                    .flex()
                    .items_center()
                    .rounded(zpx(3.0))
                    .typed(Type::Ui)
                    .cursor_pointer()
                    .when(selected, |el| el.bg(t.accent_soft).text_color(t.ink))
                    .when(!selected, |el| {
                        el.text_color(t.ink_dim).hover(move |s| s.text_color(t.ink))
                    })
                    .child(label.to_string())
                    .on_click(move |_, window, cx| on(&v, window, cx)),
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
    let t = tokens(cx);
    let step = |which: &'static str, key: Key, enabled: bool| {
        let on = on.clone();
        let id: SharedString = format!("{id}:{which}").into();
        tracked(
            id.clone(),
            div()
                .id(ElementId::Name(id))
                .relative()
                .size(zpx(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .text_color(if enabled { t.ink_dim } else { t.ink_4 })
                .child(icon(key, Size::Sm))
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                        .on_click(move |_, window, cx| on(which, window, cx))
                }),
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
                .text_color(t.ink)
                .child(display.into()),
        )
        .child(step("inc", Key::Increase, can_inc))
        .child(div().ml(zpx(8.0)).child(button(
            format!("{id}:reset"),
            "Reset",
            is_default,
            click(move |window, cx| reset("reset", window, cx)),
            cx,
        )))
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

    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }
}

/// Which dropdown is open, one at a time across the page.
#[derive(Default)]
pub struct Menus {
    pub open: Option<SharedString>,
}

/// `DropdownSelect`: opens downward at its trigger's width, sharing its border (`feedback_subtle_blended_ui`).
/// The trigger is `id`, each option `id:value`.
pub fn select(
    id: impl Into<SharedString>,
    value: &str,
    choices: Vec<Choice>,
    disabled: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let id: SharedString = id.into();
    let open = !disabled && menus.read(cx).open.as_ref() == Some(&id);
    let label = choices
        .iter()
        .find(|c| c.value == value)
        .map_or_else(|| value.to_string(), |c| c.label.clone());
    let toggle = {
        let (menus, id) = (menus.clone(), id.clone());
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            menus.update(cx, |m, cx| {
                m.open = if m.open.as_ref() == Some(&id) {
                    None
                } else {
                    Some(id.clone())
                };
                cx.notify();
            })
        }
    };
    let list = open.then(|| {
        let mut items: Vec<AnyElement> = Vec::new();
        for c in choices {
            if let Some(group) = &c.group {
                items.push(
                    div()
                        .px(zpx(10.0))
                        .pt(zpx(6.0))
                        .typed(Type::Label)
                        .text_color(t.ink_4)
                        .child(group.to_uppercase())
                        .into_any_element(),
                );
            }
            let key: SharedString = format!("{id}:{}", c.value).into();
            let (on, menus, v) = (on.clone(), menus.clone(), c.value.clone());
            let selected = c.value == value;
            items.push(
                tracked(
                    key.clone(),
                    div()
                        .id(ElementId::Name(key))
                        .relative()
                        .h(zpx(28.0))
                        .px(zpx(10.0))
                        .flex()
                        .items_center()
                        .typed(Type::Ui)
                        .text_color(if c.disabled { t.ink_4 } else { t.ink })
                        .when(selected, |el| el.bg(t.accent_soft))
                        .when(!c.disabled, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(t.panel_2))
                                .on_click(move |_, window, cx| {
                                    menus.update(cx, |m, cx| {
                                        m.open = None;
                                        cx.notify();
                                    });
                                    on(&v, window, cx);
                                })
                        })
                        .child(c.label),
                )
                .into_any_element(),
            );
        }
        let menus = menus.clone();
        deferred(
            div()
                .id(ElementId::Name(format!("{id}:list").into()))
                .absolute()
                .top_full()
                .left_0()
                .w_full()
                .max_h(zpx(280.0))
                .overflow_y_scroll()
                .occlude()
                .bg(t.panel)
                .border_1()
                .border_t_0()
                .border_color(t.edge)
                .rounded_b(zpx(4.0))
                .on_mouse_down_out(move |_, _, cx| {
                    menus.update(cx, |m, cx| {
                        m.open = None;
                        cx.notify();
                    })
                })
                .children(items),
        )
        .with_priority(1)
    });
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .min_w(zpx(176.0))
            .h(zpx(28.0))
            .px(zpx(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .map(|el| {
                if open {
                    el.rounded_t(zpx(4.0))
                } else {
                    el.rounded(zpx(4.0))
                }
            })
            .bg(t.panel)
            .typed(Type::Ui)
            .text_color(if disabled { t.ink_4 } else { t.ink })
            .child(div().truncate().child(label))
            .child(
                div()
                    .text_color(t.ink_dim)
                    .child(icon(Key::ChevronDown, Size::Xs)),
            )
            .when(!disabled, |el| el.cursor_pointer().on_click(toggle))
            .children(list),
    )
    .into_any_element()
}

/// A field committed on Enter or blur when its text differs from the saved value.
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
        let events = cx.subscribe(&input, |this: &mut Self, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let text = input.read(cx).value().to_string();
                if text.trim() != this.saved.trim() {
                    cx.emit(Committed(text));
                }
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
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w_full().child(Input::new(&self.input))
    }
}

/// A tracked wrapper so the bridge can focus a `Field` by id.
pub fn field(id: impl Into<SharedString>, field: &Entity<Field>, width: f32) -> Div {
    tracked(id, div().relative().w(zpx(width)).child(field.clone()))
}
