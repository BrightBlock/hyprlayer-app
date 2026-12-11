//! `ModelMultiSelectDialog`: filter, tick models (grouped), optionally add a typed id, then Save.
//! Its ids hang off the caller's prefix: `<id>:search`, `<id>:custom`, `<id>:custom:add`,
//! `<id>:model:<model id>`, `<id>:all`, `<id>:none`, `<id>:cancel`, `<id>:save`.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, WeakEntity, Window,
};
use gpui_component::WindowExt as _;
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::super::ui;
use super::{link, on, primary};

#[derive(Clone, Debug)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub detail: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub key: String,
    pub label: Option<String>,
    pub models: Vec<Row>,
}

pub type OnSave = Rc<dyn Fn(Vec<String>, &mut Window, &mut App)>;

pub struct Spec {
    pub id: String,
    pub search: &'static str,
    pub empty: &'static str,
    pub groups: Vec<Group>,
    pub selected: Vec<String>,
    /// Placeholder for typing an id the lists lack.
    pub custom: Option<&'static str>,
    /// What "All" ticks; `None` hides All and None.
    pub all: Option<Vec<String>>,
}

pub struct Picker {
    id: String,
    empty: &'static str,
    groups: Vec<Group>,
    chosen: Vec<String>,
    added: Vec<String>,
    all: Option<Vec<String>>,
    query: Entity<InputState>,
    custom: Option<Entity<InputState>>,
    on_save: OnSave,
    _subs: Vec<Subscription>,
}

/// Opens the dialog; the handle is for the opener's `dump` and live group updates.
pub fn open(spec: Spec, on_save: OnSave, window: &mut Window, cx: &mut App) -> WeakEntity<Picker> {
    let picker = cx.new(|cx| Picker::new(spec, on_save, window, cx));
    let weak = picker.downgrade();
    let first = Rc::new(Cell::new(true));
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        if first.replace(false) {
            let focus = picker.read(cx).query.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
        sized(dialog, Size::Xl, window)
            .title("Add models")
            .child(picker.clone())
    });
    weak
}

impl Picker {
    fn new(spec: Spec, on_save: OnSave, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(spec.search));
        let edits = cx.subscribe(&query, |_, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                cx.notify();
            }
        });
        let (custom, custom_edits) =
            spec.custom
                .map(|placeholder| {
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                    let sub =
                        cx.subscribe_in(&input, window, |this, _, e: &InputEvent, window, cx| {
                            match e {
                                InputEvent::PressEnter { .. } => this.add_typed(window, cx),
                                InputEvent::Change => cx.notify(),
                                _ => {}
                            }
                        });
                    (input, sub)
                })
                .unzip();
        Self {
            id: spec.id,
            empty: spec.empty,
            groups: spec.groups,
            chosen: spec.selected,
            added: Vec::new(),
            all: spec.all,
            query,
            custom,
            on_save,
            _subs: std::iter::once(edits).chain(custom_edits).collect(),
        }
    }

    /// The catalog refreshed while open.
    pub fn set_groups(&mut self, groups: Vec<Group>, cx: &mut Context<Self>) {
        self.groups = groups;
        cx.notify();
    }

    fn all_groups(&self) -> Vec<Group> {
        let added = (!self.added.is_empty()).then(|| Group {
            key: "__added".into(),
            label: Some("Added".into()),
            models: self
                .added
                .iter()
                .map(|id| Row {
                    id: id.clone(),
                    name: id.clone(),
                    detail: None,
                })
                .collect(),
        });
        self.groups.iter().cloned().chain(added).collect()
    }

    fn filtered(&self, cx: &App) -> Vec<Group> {
        let q = self.query.read(cx).value().trim().to_lowercase();
        self.all_groups()
            .into_iter()
            .map(|g| {
                let keep_all = q.is_empty()
                    || g.label
                        .as_deref()
                        .is_some_and(|l| l.to_lowercase().contains(&q));
                Group {
                    models: g
                        .models
                        .into_iter()
                        .filter(|m| {
                            keep_all
                                || m.name.to_lowercase().contains(&q)
                                || m.id.to_lowercase().contains(&q)
                        })
                        .collect(),
                    ..g
                }
            })
            .filter(|g| !g.models.is_empty())
            .collect()
    }

    fn add_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.custom else {
            return;
        };
        let id = input.read(cx).value().trim().to_string();
        if id.is_empty() {
            return;
        }
        let known = self
            .all_groups()
            .iter()
            .any(|g| g.models.iter().any(|m| m.id == id));
        if !known {
            self.added.push(id.clone());
        }
        if !self.chosen.contains(&id) {
            self.chosen.push(id);
        }
        input.update(cx, |i, cx| i.set_value("", window, cx));
        cx.notify();
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(i) = self.chosen.iter().position(|c| c == id) {
            self.chosen.remove(i);
        } else {
            self.chosen.push(id.to_string());
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.on_save)(self.chosen.clone(), window, cx);
        window.close_dialog(cx);
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "query": self.query.read(cx).value().to_string(),
            "custom": self.custom.as_ref().map(|i| i.read(cx).value().to_string()),
            "chosen": self.chosen,
            "added": self.added,
            "shown": self
                .filtered(cx)
                .iter()
                .map(|g| json!({ "group": g.key, "ids": g.models.iter().map(|m| &m.id).collect::<Vec<_>>() }))
                .collect::<Vec<_>>(),
        })
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let id = self.id.clone();
        let groups = self.filtered(cx);
        let query = self.query.read(cx).value().trim().to_string();
        let custom = self.custom.clone().map(|input| {
            let blank = input.read(cx).value().trim().is_empty();
            div()
                .flex()
                .gap(zpx(8.0))
                .child(tracked_with(
                    || format!("{id}:custom"),
                    div()
                        .relative()
                        .flex_1()
                        .child(ui::input(&input, window, cx)),
                ))
                .child(ui::button(
                    format!("{id}:custom:add"),
                    "Add",
                    blank,
                    on(&this, |p, window, cx| p.add_typed(window, cx)),
                    cx,
                ))
        });
        let list = if groups.is_empty() {
            div()
                .py(zpx(24.0))
                .flex()
                .justify_center()
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .child(if query.is_empty() {
                    self.empty.to_string()
                } else {
                    format!("No models match “{query}”.")
                })
        } else {
            div().children(groups.into_iter().map(|g| {
                div()
                    .mb(zpx(12.0))
                    .when_some(g.label, |el, label| {
                        el.child(
                            div()
                                .px(zpx(4.0))
                                .py(zpx(4.0))
                                .typed(Type::Label)
                                .text_color(t.ink_dim)
                                .child(label),
                        )
                    })
                    .children(g.models.into_iter().map(|m| {
                        let checked = self.chosen.contains(&m.id);
                        let key: SharedString = format!("{id}:model:{}", m.id).into();
                        let model = m.id.clone();
                        let this = this.clone();
                        tracked(
                            key.clone(),
                            div()
                                .id(ElementId::Name(key))
                                .relative()
                                .flex()
                                .items_center()
                                .gap(zpx(10.0))
                                .px(zpx(4.0))
                                .py(zpx(6.0))
                                .rounded(zpx(4.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.edge.opacity(0.4)))
                                .child(
                                    div()
                                        .size(zpx(16.0))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(zpx(3.0))
                                        .border_1()
                                        .map(|el| {
                                            if checked {
                                                el.border_color(t.accent)
                                                    .bg(t.accent)
                                                    .text_color(t.accent_ink)
                                                    .child(icon(Key::Check, IconSize::Xs))
                                            } else {
                                                el.border_color(t.edge_2)
                                            }
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .min_w_0()
                                        .child(
                                            div().typed(Type::Body).text_color(t.ink).child(m.name),
                                        )
                                        .child(
                                            div()
                                                .typed(Type::Meta)
                                                .text_color(t.ink_dim)
                                                .child(m.detail.unwrap_or(m.id)),
                                        ),
                                )
                                .on_click(move |_, _, cx| {
                                    let _ = this.update(cx, |p, cx| p.toggle(&model, cx));
                                }),
                        )
                    }))
            }))
        };
        let bulk = self.all.clone().map(|all| {
            div()
                .flex()
                .gap(zpx(8.0))
                .child(link(
                    format!("{id}:all"),
                    "All",
                    None,
                    false,
                    on(&this, move |p, _, cx| {
                        p.chosen = all.clone();
                        cx.notify();
                    }),
                    cx,
                ))
                .child(link(
                    format!("{id}:none"),
                    "None",
                    None,
                    false,
                    on(&this, |p, _, cx| {
                        p.chosen.clear();
                        cx.notify();
                    }),
                    cx,
                ))
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(tracked_with(
                || format!("{id}:search"),
                div().relative().child(
                    Input::new(&self.query).prefix(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::Search, IconSize::Sm)),
                    ),
                ),
            ))
            .children(custom)
            .child(
                div()
                    .id(ElementId::Name(format!("{id}:list").into()))
                    .max_h(zpx(384.0))
                    .overflow_y_scroll()
                    .child(list),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(12.0))
                            .child(
                                div()
                                    .typed(Type::Ui)
                                    .text_color(t.ink_dim)
                                    .child(format!("{} selected", self.chosen.len())),
                            )
                            .children(bulk),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(zpx(8.0))
                            .child(ui::button(
                                format!("{id}:cancel"),
                                "Cancel",
                                false,
                                ui::click(|window, cx| window.close_dialog(cx)),
                                cx,
                            ))
                            .child(primary(
                                format!("{id}:save"),
                                "Save",
                                false,
                                on(&this, |p, window, cx| p.save(window, cx)),
                                cx,
                            )),
                    ),
            )
    }
}
