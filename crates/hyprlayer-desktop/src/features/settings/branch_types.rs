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
use hyprlayer_core::branch_prefix::{validate_prefix, BranchPrefix};
use hyprlayer_core::error::CoreError;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::ui;

const LABEL_W: f32 = 128.0;
const PREFIX_W: f32 = 112.0;
const DUPLICATE: &str = "Another branch type already uses this prefix.";
const PLACEHOLDERS: [&str; 3] = ["Bug fix", "fix/", "fix, bug, crash"];

/// The valid rows, sent when they differ from the stored list.
pub struct Commit(pub Vec<BranchPrefix>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// The Settings page's own: a row title and core's wording for a bad prefix.
    Settings,
    /// `BranchPrefixEditor` as Project settings shows it: a section heading.
    Dialog,
}

pub struct Scope {
    pub id: &'static str,
    pub description: &'static str,
    pub look: Look,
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

/// Core's rule, capitalised; for `Look::Dialog` in `validateBranchPrefix`'s words, e.g. "Prefix
/// must not start with '-'."
fn prefix_rule(prefix: &str, look: Look) -> Option<String> {
    validate_prefix(prefix).err().map(|e| {
        if look == Look::Settings {
            let e = e.to_string();
            return e.chars().next().map_or(e.clone(), |c| {
                format!("{}{}.", c.to_uppercase(), &e[c.len_utf8()..])
            });
        }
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
fn row_errors(rows: &[Row], look: Look) -> Vec<RowError> {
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
                p => prefix_rule(p, look)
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
    /// What the rows were last seeded from or sent as; another value reseeds them.
    last_sent: Option<Vec<BranchPrefix>>,
    editing: Option<(usize, Inputs)>,
    adding: Option<Inputs>,
    disabled: bool,
    inherited: SharedString,
    /// The types the scope gets while it sets none, shown read-only.
    fallback: Vec<Row>,
}

impl EventEmitter<Commit> for BranchTypes {}

impl BranchTypes {
    pub fn new(scope: Scope, cx: &mut Context<Self>) -> Self {
        Self {
            scope,
            this: cx.weak_entity(),
            rows: Vec::new(),
            last_sent: None,
            editing: None,
            adding: None,
            disabled: false,
            inherited: "Built-in types".into(),
            fallback: Vec::new(),
        }
    }

    /// The stored list; `reseed` is false while a save is pending or failed, so a draft survives.
    pub fn follow(
        &mut self,
        value: Vec<BranchPrefix>,
        reseed: bool,
        disabled: bool,
        inherited: &str,
        fallback: &[BranchPrefix],
        cx: &mut Context<Self>,
    ) {
        if reseed && self.last_sent.as_ref() != Some(&value) {
            self.rows = value.iter().map(Row::from).collect();
            self.last_sent = Some(value);
            self.editing = None;
        }
        self.disabled = disabled;
        self.inherited = SharedString::from(inherited.to_string());
        self.fallback = fallback.iter().map(Row::from).collect();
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
        if row_errors(&self.rows, self.scope.look)
            .iter()
            .any(|(l, p)| l.is_some() || p.is_some())
        {
            return;
        }
        let records: Vec<BranchPrefix> = self.rows.iter().map(Row::record).collect();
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
                        // Focus lands on its next field after the blur.
                        cx.defer_in(window, move |this, window, cx| {
                            let moved_within = this
                                .editing
                                .as_ref()
                                .is_some_and(|(at, inputs)| *at == i && inputs.focused(window, cx));
                            if !moved_within {
                                this.close(i, cx);
                            }
                        });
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
            && valid(&row_errors(&self.rows, self.scope.look), i)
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
        prefix_rule(prefix, self.scope.look).or_else(|| {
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

    fn settings(&self) -> bool {
        self.scope.look == Look::Settings
    }

    /// A glyph button: the Settings page's 24px `IconButton`, or the dialog's `ROW_BUTTON`.
    #[allow(clippy::too_many_arguments)]
    fn glyph(
        &self,
        id: String,
        key: Key,
        size: Size,
        disabled: bool,
        danger: bool,
        on: ui::Click,
        cx: &App,
    ) -> Stateful<Div> {
        if self.settings() {
            ui::icon_button(id, key, disabled, on, cx)
        } else {
            row_button(id, key, size, disabled, danger, on, cx)
        }
    }

    /// A field at its column's width; the dialog's is `TextInput className="py-1"`.
    fn field(
        &self,
        id: String,
        input: &Entity<InputState>,
        column: Column,
        invalid: bool,
        window: &Window,
        cx: &App,
    ) -> Div {
        let (width, mono) = column.look();
        let field: Input = if self.settings() {
            ui::input(input, window, cx)
        } else {
            let t = tokens(cx);
            let body = Type::Body.spec();
            let field = ui::input(input, window, cx)
                .disabled(self.disabled)
                .when(mono, |el| el.font_family(fonts::MONO))
                .when(invalid, |el| el.border_color(t.bad.opacity(0.6)));
            <Input as gpui::Styled>::h(field, zpx(body.size * body.line_height + 10.0))
        };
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

    /// A row's error under it.
    fn message(&self, id: String, message: String, cx: &App) -> Div {
        let el = if self.settings() {
            div().child(ui::note(message, true, cx))
        } else {
            div()
                .mt(zpx(4.0))
                .typed(Type::Ui)
                .text_color(tokens(cx).bad)
                .child(message)
        };
        tracked(id, el.pl(zpx(4.0)))
    }

    /// An inherited type: the same columns, dimmed, with no controls.
    fn render_fallback(&self, i: usize, row: &Row, cx: &App) -> Div {
        let t = tokens(cx);
        let settings = self.settings();
        let cell = |w: Option<f32>| {
            div()
                .px(zpx(10.0))
                .when(!settings, |el| el.py(zpx(4.0)))
                .truncate()
                .text_color(t.ink_dim)
                .map(|el| match w {
                    Some(w) => el.w(zpx(w)).flex_none(),
                    None => el.flex_1().min_w_0(),
                })
        };
        tracked(
            self.key(format!("inherited:{i}")),
            div()
                .relative()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .child(
                    cell(Some(LABEL_W))
                        .typed(Type::Body)
                        .child(row.label.clone()),
                )
                .child(
                    cell(Some(PREFIX_W))
                        .typed(Type::Meta)
                        .child(row.prefix.clone()),
                )
                .child(
                    cell(None)
                        .typed(Type::Body)
                        .child(if row.keywords.is_empty() {
                            "—".to_string()
                        } else {
                            row.keywords.clone()
                        }),
                ),
        )
    }

    fn render_row(&self, i: usize, row: &Row, error: &RowError, window: &Window, cx: &App) -> Div {
        let t = tokens(cx);
        let disabled = self.disabled;
        let settings = self.settings();
        let last = self.rows.len().saturating_sub(1);
        let editing = self.editing.as_ref().filter(|(at, _)| *at == i);
        let cell = |w: Option<f32>| {
            div()
                .px(zpx(10.0))
                .when(!settings, |el| el.py(zpx(4.0)))
                .truncate()
                .map(|el| match w {
                    Some(w) => el.w(zpx(w)).flex_none(),
                    None => el.flex_1().min_w_0(),
                })
        };
        let open = row_button(
            self.key(format!("{i}:edit")),
            Key::Edit,
            Size::Xs,
            disabled,
            false,
            self.act(move |this, window, cx| this.edit(i, window, cx)),
            cx,
        );
        let fields: Vec<gpui::AnyElement> = match editing {
            Some((_, inputs)) => [
                self.field(
                    self.key(format!("{i}:label")),
                    &inputs.fields[0],
                    Column::Label,
                    error.0.is_some(),
                    window,
                    cx,
                )
                .into_any_element(),
                self.field(
                    self.key(format!("{i}:prefix")),
                    &inputs.fields[1],
                    Column::Prefix,
                    error.1.is_some(),
                    window,
                    cx,
                )
                .into_any_element(),
                self.field(
                    self.key(format!("{i}:keywords")),
                    &inputs.fields[2],
                    Column::Keywords,
                    false,
                    window,
                    cx,
                )
                .into_any_element(),
            ]
            .into_iter()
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
                open.into_any_element(),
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
        // The Settings page shows a row's error while it's closed too.
        let message = (settings || editing.is_some())
            .then(|| error.0.clone().or_else(|| error.1.clone()))
            .flatten()
            .map(|m| self.message(self.key(format!("{i}:error")), m, cx));
        div()
            .flex()
            .flex_col()
            .when(settings, |el| el.gap(zpx(4.0)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(if settings { 4.0 } else { 8.0 }))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(zpx(8.0))
                            .children(fields),
                    )
                    .child(self.glyph(
                        self.key(format!("{i}:up")),
                        Key::ArrowUp,
                        Size::Sm,
                        disabled || i == 0,
                        false,
                        self.act(swap(-1)),
                        cx,
                    ))
                    .child(self.glyph(
                        self.key(format!("{i}:down")),
                        Key::ArrowDown,
                        Size::Sm,
                        disabled || i == last,
                        false,
                        self.act(swap(1)),
                        cx,
                    ))
                    .child(self.glyph(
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

    fn render_adding(&self, inputs: &Inputs, window: &Window, cx: &App) -> Div {
        let t = tokens(cx);
        let settings = self.settings();
        let row = inputs.values(cx);
        let error = self.add_error(&row);
        let ready = self.can_add(&row) && !self.disabled;
        div()
            .flex()
            .flex_col()
            .when(settings, |el| el.gap(zpx(4.0)))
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
                        Column::Label,
                        false,
                        window,
                        cx,
                    ))
                    .child(self.field(
                        self.key("new:prefix"),
                        &inputs.fields[1],
                        Column::Prefix,
                        error.is_some(),
                        window,
                        cx,
                    ))
                    .child(self.field(
                        self.key("new:keywords"),
                        &inputs.fields[2],
                        Column::Keywords,
                        false,
                        window,
                        cx,
                    ))
                    .child(self.glyph(
                        self.key("new:cancel"),
                        Key::Close,
                        Size::Xs,
                        !settings && self.disabled,
                        true,
                        self.act(|this, _, cx| {
                            this.adding = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(
                        self.glyph(
                            self.key("new:confirm"),
                            Key::Add,
                            Size::Xs,
                            !ready,
                            false,
                            self.act(|this, _, cx| this.confirm_add(cx)),
                            cx,
                        )
                        .when(!settings, |el| el.text_color(t.accent)),
                    ),
            )
            .children(error.map(|m| self.message(self.key("new:error"), m, cx)))
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "rows": self.rows.iter().map(Row::json).collect::<Vec<_>>(),
            "errors": row_errors(&self.rows, self.scope.look).into_iter().map(|(l, p)| json!({ "label": l, "prefix": p })).collect::<Vec<_>>(),
            "editing": self.editing.as_ref().map(|(i, inputs)| json!({ "index": i, "values": inputs.values(cx).json() })),
            "adding": self.adding.as_ref().map(|inputs| {
                let r = inputs.values(cx);
                json!({ "values": r.json(), "error": self.add_error(&r), "ready": self.can_add(&r) })
            }),
        })
    }
}

impl Render for BranchTypes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let settings = self.settings();
        let empty = self.rows.is_empty() && self.adding.is_none();
        let errors = row_errors(&self.rows, self.scope.look);
        let title = if settings {
            div()
                .typed(Type::Body)
                .text_color(t.ink)
                .child("Branch types")
        } else {
            div()
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child("BRANCH TYPES")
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
        let add_disabled = self.disabled || self.adding.is_some();
        let on_add = self.act(|this, window, cx| this.open_add(window, cx));
        let add = if settings {
            ui::icon_button(self.key("add"), Key::Add, add_disabled, on_add, cx).size(zpx(32.0))
        } else {
            hyprlayer_ui::button::square_icon_button(
                self.key("add"),
                Key::Add,
                32.0,
                Size::Md,
                add_disabled,
                on_add,
                cx,
            )
        };
        // The Settings page pads each header cell; the dialog pads the header row.
        let label = |text: &'static str, w: Option<f32>| {
            div()
                .when(settings, |el| el.px(zpx(10.0)))
                .map(|el| match w {
                    Some(w) => el.w(zpx(w)).flex_none(),
                    None => el.flex_1().min_w_0(),
                })
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child(text)
        };
        let rows: Vec<Div> = if empty {
            self.fallback
                .iter()
                .enumerate()
                .map(|(i, row)| self.render_fallback(i, row, cx))
                .collect()
        } else {
            self.rows
                .iter()
                .enumerate()
                .map(|(i, row)| self.render_row(i, row, &errors[i], window, cx))
                .chain(
                    self.adding
                        .as_ref()
                        .map(|a| self.render_adding(a, window, cx)),
                )
                .collect()
        };
        let table = !rows.is_empty();
        div()
            .flex()
            .flex_col()
            .when(settings, |el| el.gap(zpx(6.0)))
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
                        .mb(zpx(12.0))
                        .when(!settings, |el| el.mt(zpx(6.0)).max_w(zpx(576.0))),
                )
            })
            .when(table, |el| {
                el.child(
                    div()
                        .when(!settings, |el| el.mb(zpx(4.0)).px(zpx(10.0)))
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(label("LABEL", Some(LABEL_W)))
                        .child(label("PREFIX", Some(PREFIX_W)))
                        .child(label("KEYWORDS", None)),
                )
                .child(
                    div()
                        .when(!settings, |el| el.mb(zpx(12.0)))
                        .flex()
                        .flex_col()
                        .gap(zpx(if settings { 6.0 } else { 2.0 }))
                        .children(rows),
                )
            })
    }
}

#[derive(Clone, Copy)]
enum Column {
    Label,
    Prefix,
    Keywords,
}

impl Column {
    /// The width it takes, or the rest of the row, and whether it's set in mono.
    fn look(self) -> (Option<f32>, bool) {
        match self {
            Self::Label => (Some(LABEL_W), false),
            Self::Prefix => (Some(PREFIX_W), true),
            Self::Keywords => (None, false),
        }
    }
}
