//! `BranchPrefixEditor`: the branch types a workstream can pick, for the global settings and for one
//! repo. The owner pushes the stored list in with `follow` and saves what `Commit` sends.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, App, AppContext as _, Context, Div, ElementId, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use hyprlayer_core::branch_prefix::{validate_prefix, BranchPrefix};
use hyprlayer_core::error::CoreError;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::ui;

const LABEL_W: f32 = 128.0;
const PREFIX_W: f32 = 112.0;
const DUPLICATE: &str = "Another branch type already uses this prefix.";
const PLACEHOLDERS: [&str; 3] = [
    "Bug fix",
    "fix/",
    "fix, bug, crash — single words; empty uses the label, \"-\" never suggests",
];

/// The valid rows, sent when they differ from the stored list.
pub struct Commit(pub Vec<BranchPrefix>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Heading {
    /// A `SettingRow` title.
    Row,
    /// `SectionHeading`.
    Section,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// Edit and Done buttons; a blur only commits.
    Buttons,
    /// A pencil opens the row; Enter, or focus leaving the row, closes it.
    Blur,
}

pub struct Scope {
    pub id: &'static str,
    pub heading: Heading,
    pub description: &'static str,
    pub finish: Finish,
}

/// A branch type as typed, before trimming.
#[derive(Clone, Default, PartialEq)]
struct Row {
    label: String,
    prefix: String,
    keywords: String,
}

impl Row {
    fn from(p: &BranchPrefix) -> Self {
        Self {
            label: p.label.clone(),
            prefix: p.prefix.clone(),
            keywords: p.keywords.join(", "),
        }
    }

    fn record(&self) -> BranchPrefix {
        BranchPrefix {
            label: self.label.trim().into(),
            prefix: self.prefix.trim().into(),
            keywords: self
                .keywords
                .split(',')
                .map(|k| k.trim().to_lowercase())
                .filter(|k| !k.is_empty())
                .collect(),
        }
    }

    fn json(&self) -> Value {
        json!({ "label": self.label, "prefix": self.prefix, "keywords": self.keywords })
    }
}

type RowError = (Option<String>, Option<String>);

/// `validateBranchPrefix`'s wording over core's rule, e.g. "Prefix must not start with '-'."
fn prefix_rule(prefix: &str) -> Option<String> {
    validate_prefix(prefix).err().map(|e| {
        let detail = match e {
            CoreError::BranchPrefixInvalid { detail } => detail,
            other => other.to_string(),
        };
        let lead = format!("branch prefix {prefix:?} ");
        let rule = detail.strip_prefix(&lead).unwrap_or(&detail);
        let rule = match rule {
            "has a path segment starting with '.'" => "a path segment must not start with '.'",
            "has a path segment ending in '.lock'" => "a path segment must not end in '.lock'",
            other => other,
        };
        format!("Prefix {rule}.")
    })
}

/// `validatePrefixList`: (label, prefix) errors per row.
fn row_errors(rows: &[Row]) -> Vec<RowError> {
    let mut seen = HashSet::new();
    rows.iter()
        .map(|r| {
            let label = r
                .label
                .trim()
                .is_empty()
                .then(|| "Every branch type needs a label.".to_string());
            let prefix = match r.prefix.trim() {
                "" => Some("This branch type needs a prefix.".to_string()),
                p => prefix_rule(p)
                    .or_else(|| (!seen.insert(p.to_string())).then(|| DUPLICATE.into())),
            };
            (label, prefix)
        })
        .collect()
}

fn valid(errors: &[RowError], i: usize) -> bool {
    errors
        .get(i)
        .is_none_or(|(l, p)| l.is_none() && p.is_none())
}

/// `ROW_BUTTON`: a small ghost button around one glyph; `danger` reddens it on hover.
pub fn row_button(
    id: String,
    key: Key,
    size: Size,
    disabled: bool,
    danger: bool,
    on: ui::Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id.into()))
            .relative()
            .flex_none()
            .flex()
            .items_center()
            .px(zpx(4.0))
            .py(zpx(2.0))
            .rounded(zpx(4.0))
            .text_color(t.ink_dim)
            .child(icon(key, size))
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| {
                        let s = s.bg(t.edge.opacity(0.6));
                        if danger {
                            s.text_color(t.bad)
                        } else {
                            s
                        }
                    })
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// `IconButton`: 32px square around a `md` glyph.
pub fn icon_button(
    id: impl Into<SharedString>,
    key: Key,
    disabled: bool,
    on: ui::Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .size(zpx(32.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .text_color(t.ink_dim)
            .child(icon(key, Size::Md))
            .when(disabled, |el| el.opacity(0.5))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// Label, prefix, keywords.
struct Inputs {
    fields: [Entity<InputState>; 3],
    _events: Vec<Subscription>,
}

impl Inputs {
    fn values(&self, cx: &App) -> Row {
        let v = |i: usize| self.fields[i].read(cx).value().to_string();
        Row {
            label: v(0),
            prefix: v(1),
            keywords: v(2),
        }
    }

    fn focused(&self, window: &Window, cx: &App) -> bool {
        self.fields
            .iter()
            .any(|f| f.read(cx).focus_handle(cx).is_focused(window))
    }
}

pub struct BranchTypes {
    scope: Scope,
    this: WeakEntity<Self>,
    rows: Vec<Row>,
    /// The stored list, as the owner last pushed it.
    value: Vec<BranchPrefix>,
    /// What the rows were last seeded from or sent as; another value reseeds them.
    last_sent: Option<Vec<BranchPrefix>>,
    editing: Option<(usize, Inputs)>,
    adding: Option<Inputs>,
    disabled: bool,
    inherited: SharedString,
}

impl EventEmitter<Commit> for BranchTypes {}

impl BranchTypes {
    pub fn new(scope: Scope, cx: &mut Context<Self>) -> Self {
        Self {
            scope,
            this: cx.weak_entity(),
            rows: Vec::new(),
            value: Vec::new(),
            last_sent: None,
            editing: None,
            adding: None,
            disabled: false,
            inherited: "Built-in types".into(),
        }
    }

    /// The stored list; `reseed` is false while a save is pending or failed, so a draft survives.
    pub fn follow(
        &mut self,
        value: Vec<BranchPrefix>,
        reseed: bool,
        disabled: bool,
        inherited: &str,
        cx: &mut Context<Self>,
    ) {
        if reseed && self.last_sent.as_ref() != Some(&value) {
            self.rows = value.iter().map(Row::from).collect();
            self.last_sent = Some(value.clone());
            self.editing = None;
        }
        self.value = value;
        self.disabled = disabled;
        self.inherited = SharedString::from(inherited.to_string());
        cx.notify();
    }

    /// Whether `focus` is one of the open row's or the add row's fields.
    pub fn owns(&self, focus: &FocusHandle, cx: &App) -> bool {
        self.editing
            .iter()
            .map(|(_, inputs)| inputs)
            .chain(&self.adding)
            .flat_map(|inputs| &inputs.fields)
            .any(|f| f.read(cx).focus_handle(cx) == *focus)
    }

    fn key(&self, what: impl std::fmt::Display) -> String {
        format!("{}:{what}", self.scope.id)
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        if row_errors(&self.rows)
            .iter()
            .any(|(l, p)| l.is_some() || p.is_some())
        {
            return;
        }
        let records: Vec<BranchPrefix> = self.rows.iter().map(Row::record).collect();
        if records == self.value {
            return;
        }
        self.last_sent = Some(records.clone());
        cx.emit(Commit(records));
    }

    fn inputs(
        &self,
        values: &Row,
        on: impl Fn(&mut Self, &InputEvent, &mut Window, &mut Context<Self>) + Clone + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Inputs {
        let texts = [&values.label, &values.prefix, &values.keywords];
        let fields: [Entity<InputState>; 3] = std::array::from_fn(|i| {
            let (text, placeholder) = (texts[i].clone(), PLACEHOLDERS[i]);
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(text)
            })
        });
        let events = fields
            .iter()
            .map(|f| {
                let on = on.clone();
                cx.subscribe_in(f, window, move |this, _, e: &InputEvent, window, cx| {
                    on(this, e, window, cx)
                })
            })
            .collect();
        fields[0].read(cx).focus_handle(cx).focus(window, cx);
        Inputs {
            fields,
            _events: events,
        }
    }

    fn edit(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.done(cx);
        // The open row is invalid, so it stays open.
        if self.editing.is_some() {
            return;
        }
        let Some(row) = self.rows.get(i).cloned() else {
            return;
        };
        let inputs = self.inputs(
            &row,
            move |this, e, window, cx| {
                let Some(values) = this
                    .editing
                    .as_ref()
                    .filter(|(at, _)| *at == i)
                    .map(|(_, inputs)| inputs.values(cx))
                else {
                    return;
                };
                match e {
                    InputEvent::Change => {
                        if let Some(row) = this.rows.get_mut(i) {
                            *row = values;
                        }
                    }
                    InputEvent::PressEnter { .. } => this.done(cx),
                    InputEvent::Blur => {
                        this.commit(cx);
                        if this.scope.finish == Finish::Blur {
                            // Focus lands on its next field after the blur.
                            cx.defer_in(window, move |this, window, cx| {
                                let moved_within =
                                    this.editing.as_ref().is_some_and(|(at, inputs)| {
                                        *at == i && inputs.focused(window, cx)
                                    });
                                if !moved_within {
                                    this.close(i, cx);
                                }
                            });
                        }
                    }
                    InputEvent::Focus => {}
                }
                cx.notify();
            },
            window,
            cx,
        );
        self.editing = Some((i, inputs));
        cx.notify();
    }

    /// Leaves row `i` unless it is invalid.
    fn close(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.editing.as_ref().is_some_and(|(at, _)| *at == i)
            && valid(&row_errors(&self.rows), i)
        {
            self.editing = None;
            cx.notify();
        }
    }

    /// Commits, and leaves editing unless the row is invalid.
    fn done(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.editing.as_ref().map(|(i, _)| *i) else {
            return;
        };
        self.commit(cx);
        self.close(i, cx);
    }

    fn change(&mut self, rows: Vec<Row>, cx: &mut Context<Self>) {
        self.rows = rows;
        self.editing = None;
        self.commit(cx);
        cx.notify();
    }

    fn open_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding.is_some() {
            return;
        }
        let inputs = self.inputs(
            &Row::default(),
            |this, e, _, cx| match e {
                InputEvent::PressEnter { .. } => this.confirm_add(cx),
                _ => cx.notify(),
            },
            window,
            cx,
        );
        self.adding = Some(inputs);
        cx.notify();
    }

    fn add_error(&self, row: &Row) -> Option<String> {
        let prefix = row.prefix.trim();
        if prefix.is_empty() {
            return None;
        }
        prefix_rule(prefix).or_else(|| {
            self.rows
                .iter()
                .any(|r| r.prefix.trim() == prefix)
                .then(|| DUPLICATE.into())
        })
    }

    fn can_add(&self, row: &Row) -> bool {
        !row.label.trim().is_empty()
            && !row.prefix.trim().is_empty()
            && self.add_error(row).is_none()
    }

    fn confirm_add(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.adding.as_ref().map(|a| a.values(cx)) else {
            return;
        };
        if !self.can_add(&row) || self.disabled {
            return;
        }
        let rows = self.rows.iter().cloned().chain([row]).collect();
        self.adding = None;
        self.change(rows, cx);
    }

    fn act(&self, f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> ui::Click {
        let this = self.this.clone();
        ui::click(move |window, cx| {
            let _ = this.update(cx, |this, cx| f(this, window, cx));
        })
    }

    /// `TextInput className="py-1"`, at a fixed width or the rest of the row.
    fn field(
        &self,
        id: String,
        input: &Entity<InputState>,
        width: Option<f32>,
        mono: bool,
        invalid: bool,
        cx: &App,
    ) -> Div {
        let t = tokens(cx);
        let body = Type::Body.spec();
        let field: Input = ui::input(input, cx)
            .disabled(self.disabled)
            .when(mono, |el| el.font_family(fonts::MONO))
            .when(invalid, |el| el.border_color(t.bad.opacity(0.6)));
        let field = <Input as gpui::Styled>::h(field, zpx(body.size * body.line_height + 10.0));
        tracked(
            id,
            div()
                .relative()
                .map(|el| match width {
                    Some(w) => el.w(zpx(w)).flex_none(),
                    None => el.flex_1().min_w_0(),
                })
                .child(field),
        )
    }

    fn alert(&self, id: String, message: String, cx: &App) -> Div {
        tracked(
            id,
            div()
                .mt(zpx(4.0))
                .pl(zpx(4.0))
                .typed(Type::Ui)
                .text_color(tokens(cx).bad)
                .child(message),
        )
    }

    fn render_row(&self, i: usize, row: &Row, error: &RowError, cx: &App) -> Div {
        let t = tokens(cx);
        let disabled = self.disabled;
        let last = self.rows.len().saturating_sub(1);
        let editing = self.editing.as_ref().filter(|(at, _)| *at == i);
        let cell = |w: Option<f32>| {
            div()
                .px(zpx(10.0))
                .py(zpx(4.0))
                .truncate()
                .map(|el| match w {
                    Some(w) => el.w(zpx(w)).flex_none(),
                    None => el.flex_1().min_w_0(),
                })
        };
        let open = |this: &Self| match this.scope.finish {
            Finish::Buttons => ui::button(
                this.key(format!("{i}:edit")),
                "Edit",
                disabled,
                this.act(move |this, window, cx| this.edit(i, window, cx)),
                cx,
            ),
            Finish::Blur => row_button(
                this.key(format!("{i}:edit")),
                Key::Edit,
                Size::Xs,
                disabled,
                false,
                this.act(move |this, window, cx| this.edit(i, window, cx)),
                cx,
            ),
        };
        let fields: Vec<gpui::AnyElement> = match editing {
            Some((_, inputs)) => [
                self.field(
                    self.key(format!("{i}:label")),
                    &inputs.fields[0],
                    Some(LABEL_W),
                    false,
                    error.0.is_some(),
                    cx,
                )
                .into_any_element(),
                self.field(
                    self.key(format!("{i}:prefix")),
                    &inputs.fields[1],
                    Some(PREFIX_W),
                    true,
                    error.1.is_some(),
                    cx,
                )
                .into_any_element(),
                self.field(
                    self.key(format!("{i}:keywords")),
                    &inputs.fields[2],
                    None,
                    false,
                    false,
                    cx,
                )
                .into_any_element(),
            ]
            .into_iter()
            .chain((self.scope.finish == Finish::Buttons).then(|| {
                ui::button(
                    self.key(format!("{i}:done")),
                    "Done",
                    disabled,
                    self.act(|this, _, cx| this.done(cx)),
                    cx,
                )
                .into_any_element()
            }))
            .collect(),
            None => vec![
                cell(Some(LABEL_W))
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child(row.label.clone())
                    .into_any_element(),
                cell(Some(PREFIX_W))
                    .typed(Type::Meta)
                    .text_color(t.ink)
                    .child(row.prefix.clone())
                    .into_any_element(),
                cell(None)
                    .typed(Type::Body)
                    .text_color(t.ink_dim)
                    .child(if row.keywords.is_empty() {
                        "—".to_string()
                    } else {
                        row.keywords.clone()
                    })
                    .into_any_element(),
                open(self).into_any_element(),
            ],
        };
        let swap = move |delta: isize| {
            move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                let Some(j) = i.checked_add_signed(delta).filter(|j| *j < this.rows.len()) else {
                    return;
                };
                let mut rows = this.rows.clone();
                rows.swap(i, j);
                this.change(rows, cx);
            }
        };
        let message = editing
            .and(error.0.clone().or_else(|| error.1.clone()))
            .map(|m| self.alert(self.key(format!("{i}:error")), m, cx));
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .children(fields)
                    .child(row_button(
                        self.key(format!("{i}:up")),
                        Key::ArrowUp,
                        Size::Sm,
                        disabled || i == 0,
                        false,
                        self.act(swap(-1)),
                        cx,
                    ))
                    .child(row_button(
                        self.key(format!("{i}:down")),
                        Key::ArrowDown,
                        Size::Sm,
                        disabled || i == last,
                        false,
                        self.act(swap(1)),
                        cx,
                    ))
                    .child(row_button(
                        self.key(format!("{i}:remove")),
                        Key::Close,
                        Size::Sm,
                        disabled,
                        true,
                        self.act(move |this, _, cx| {
                            if i < this.rows.len() {
                                let rows = this
                                    .rows
                                    .iter()
                                    .enumerate()
                                    .filter(|(j, _)| *j != i)
                                    .map(|(_, r)| r.clone())
                                    .collect();
                                this.change(rows, cx);
                            }
                        }),
                        cx,
                    )),
            )
            .children(message)
    }

    fn render_adding(&self, inputs: &Inputs, cx: &App) -> Div {
        let t = tokens(cx);
        let row = inputs.values(cx);
        let error = self.add_error(&row);
        let ready = self.can_add(&row) && !self.disabled;
        div()
            .flex()
            .flex_col()
            .p(zpx(6.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_dashed()
            .border_color(t.edge)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(self.field(
                        self.key("new:label"),
                        &inputs.fields[0],
                        Some(LABEL_W),
                        false,
                        false,
                        cx,
                    ))
                    .child(self.field(
                        self.key("new:prefix"),
                        &inputs.fields[1],
                        Some(PREFIX_W),
                        true,
                        error.is_some(),
                        cx,
                    ))
                    .child(self.field(
                        self.key("new:keywords"),
                        &inputs.fields[2],
                        None,
                        false,
                        false,
                        cx,
                    ))
                    .child(row_button(
                        self.key("new:cancel"),
                        Key::Close,
                        Size::Xs,
                        self.disabled,
                        true,
                        self.act(|this, _, cx| {
                            this.adding = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(
                        row_button(
                            self.key("new:confirm"),
                            Key::Add,
                            Size::Xs,
                            !ready,
                            false,
                            self.act(|this, _, cx| this.confirm_add(cx)),
                            cx,
                        )
                        .text_color(t.accent),
                    ),
            )
            .children(error.map(|m| self.alert(self.key("new:error"), m, cx)))
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "rows": self.rows.iter().map(Row::json).collect::<Vec<_>>(),
            "errors": row_errors(&self.rows).into_iter().map(|(l, p)| json!({ "label": l, "prefix": p })).collect::<Vec<_>>(),
            "editing": self.editing.as_ref().map(|(i, inputs)| json!({ "index": i, "values": inputs.values(cx).json() })),
            "adding": self.adding.as_ref().map(|inputs| {
                let r = inputs.values(cx);
                json!({ "values": r.json(), "error": self.add_error(&r), "ready": self.can_add(&r) })
            }),
        })
    }
}

impl Render for BranchTypes {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let empty = self.rows.is_empty() && self.adding.is_none();
        let errors = row_errors(&self.rows);
        let title = match self.scope.heading {
            Heading::Row => div()
                .typed(Type::Body)
                .text_color(t.ink)
                .child("Branch types"),
            Heading::Section => div()
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child("BRANCH TYPES"),
        };
        let inherited = empty.then(|| {
            div()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(
                    div()
                        .flex_none()
                        .size(zpx(6.0))
                        .rounded_full()
                        .bg(t.ink_dim.opacity(0.6)),
                )
                .child(self.inherited.clone())
        });
        let add = icon_button(
            self.key("add"),
            Key::Add,
            self.disabled || self.adding.is_some(),
            self.act(|this, window, cx| this.open_add(window, cx)),
            cx,
        );
        let label = |text: &'static str, w: Option<f32>| {
            div()
                .map(|el| match w {
                    Some(w) => el.w(zpx(w)).flex_none(),
                    None => el.flex_1().min_w_0(),
                })
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child(text)
        };
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(12.0))
                    .child(title)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(zpx(8.0))
                            .children(inherited)
                            .child(add),
                    ),
            )
            .when(empty, |el| {
                el.child(
                    ui::card_desc(self.scope.description, cx)
                        .mt(zpx(6.0))
                        .mb(zpx(12.0))
                        .max_w(zpx(576.0)),
                )
            })
            .when(!empty, |el| {
                el.child(
                    div()
                        .mb(zpx(4.0))
                        .px(zpx(10.0))
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(label("LABEL", Some(LABEL_W)))
                        .child(label("PREFIX", Some(PREFIX_W)))
                        .child(label("KEYWORDS", None)),
                )
                .child(
                    div()
                        .mb(zpx(12.0))
                        .flex()
                        .flex_col()
                        .gap(zpx(2.0))
                        .children(
                            self.rows
                                .iter()
                                .enumerate()
                                .map(|(i, row)| self.render_row(i, row, &errors[i], cx)),
                        )
                        .children(self.adding.as_ref().map(|a| self.render_adding(a, cx))),
                )
            })
    }
}
