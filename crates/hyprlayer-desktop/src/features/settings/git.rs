//! Git (`GitSettings.tsx`, `BranchPrefixEditor.tsx`): the branch name prefix, the branch types a
//! workstream can pick, and what archiving and merging do.

use std::collections::HashSet;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, App, AppContext as _, Context, Div, ElementId, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::branch_prefix::{validate_prefix, BranchPrefix};
use hyprlayer_core::settings::{AppSettings, GitSettings, DEFAULT_BRANCH_PREFIX};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::ui::{self, click, Click, Committed, Field};
use super::{Ctx, Tab};
use crate::query::{fetch, Query};

const SAMPLE_SLUG: &str = "add-login";
const CUSTOM_SEED: &str = "feature/";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Default,
    Github,
    Custom,
}

impl Mode {
    fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Github => "github",
            Self::Custom => "custom",
        }
    }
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
}

type RowError = (Option<String>, Option<String>);

fn prefix_rule(prefix: &str) -> Option<String> {
    validate_prefix(prefix).err().map(|e| {
        let e = e.to_string();
        e.chars().next().map_or(e.clone(), |c| {
            format!("{}{}.", c.to_uppercase(), &e[c.len_utf8()..])
        })
    })
}

/// `validatePrefixList`: (label, prefix) errors per row.
fn row_errors(rows: &[Row]) -> Vec<RowError> {
    let mut seen = HashSet::new();
    rows.iter()
        .map(|r| {
            let prefix = r.prefix.trim();
            let label = r
                .label
                .trim()
                .is_empty()
                .then(|| "Every branch type needs a label.".to_string());
            let prefix = match prefix {
                "" => Some("This branch type needs a prefix.".to_string()),
                p => prefix_rule(p).or_else(|| {
                    (!seen.insert(p.to_string()))
                        .then(|| "Another branch type already uses this prefix.".to_string())
                }),
            };
            (label, prefix)
        })
        .collect()
}

const PLACEHOLDERS: [&str; 3] = [
    "Bug fix",
    "fix/",
    "fix, bug, crash — single words; empty uses the label, \"-\" never suggests",
];

/// Three inputs: label, prefix, keywords.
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
}

pub struct Git {
    ctx: Ctx,
    this: WeakEntity<Self>,
    username: Entity<Query<(), Option<String>>>,
    custom: Entity<Field>,
    seeded: bool,
    rows: Vec<Row>,
    /// What the rows were last seeded from or sent as; another value reseeds them.
    last_sent: Option<Vec<BranchPrefix>>,
    editing: Option<(usize, Inputs)>,
    adding: Option<Inputs>,
    _subscriptions: Vec<Subscription>,
}

fn mode(git: &GitSettings, gh: Option<&str>) -> Mode {
    match git.branch_prefix.as_deref() {
        None => Mode::Default,
        Some(p) if gh == Some(p) => Mode::Github,
        Some(_) => Mode::Custom,
    }
}

impl Git {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let username = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c: Arc<RpcClient>, ()| async move { c.github_username().await }),
                ctx.connection.clone(),
                ctx.io.clone(),
                cx,
            )
        });
        let custom = cx.new(|cx| Field::new(CUSTOM_SEED, CUSTOM_SEED, false, window, cx));
        let input = custom.read(cx).input.clone();
        let subscriptions = vec![
            cx.observe_in(&ctx.settings, window, |this, _, window, cx| {
                this.follow(window, cx);
                cx.notify();
            }),
            cx.observe(&username, |_, _, cx| cx.notify()),
            cx.subscribe(&custom, |this, _, Committed(text), cx| {
                this.set_prefix(Some(text.clone()), cx)
            }),
            cx.subscribe(&input, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Focus) && this.mode(cx) != Some(Mode::Custom) {
                    let text = this.custom.read(cx).text(cx);
                    this.set_prefix(Some(text), cx);
                }
            }),
        ];
        let mut this = Self {
            ctx: ctx.clone(),
            this: cx.weak_entity(),
            username,
            custom,
            seeded: false,
            rows: Vec::new(),
            last_sent: None,
            editing: None,
            adding: None,
            _subscriptions: subscriptions,
        };
        this.follow(window, cx);
        this
    }

    fn gh_prefix(&self, cx: &App) -> Option<String> {
        self.username
            .read(cx)
            .last()
            .cloned()
            .flatten()
            .map(|login| format!("{login}/"))
    }

    fn mode(&self, cx: &App) -> Option<Mode> {
        let view = self.ctx.settings.read(cx).view()?;
        Some(mode(&view.git, self.gh_prefix(cx).as_deref()))
    }

    /// Seeds the custom prefix once, follows the stored one while idle (a failed write keeps the
    /// draft), and reseeds the branch types when they changed elsewhere.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.ctx.settings.read(cx);
        let Some(view) = store.view() else {
            return;
        };
        let idle = store.pending() == 0;
        let clean = idle && store.error.is_none();
        let gh = self.gh_prefix(cx);
        let stored = view.git.branch_prefix.clone();
        if !self.seeded {
            self.seeded = true;
            let seed = stored
                .clone()
                .filter(|p| gh.as_deref() != Some(p.as_str()))
                .unwrap_or_else(|| CUSTOM_SEED.into());
            self.custom.update(cx, |f, cx| f.sync(&seed, window, cx));
        } else if idle && mode(&view.git, gh.as_deref()) == Mode::Custom {
            let stored = stored.unwrap_or_default();
            self.custom.update(cx, |f, cx| f.sync(&stored, window, cx));
        }
        let value = view.git.prefixes.clone().unwrap_or_default();
        if clean && self.last_sent.as_ref() != Some(&value) {
            self.rows = value.iter().map(Row::from).collect();
            self.last_sent = Some(value);
            self.editing = None;
        }
    }

    fn save(&self, patch: impl Fn(&mut AppSettings) + 'static, cx: &mut App) {
        self.ctx.settings.update(cx, |s, cx| s.save(patch, cx));
    }

    fn set_prefix(&mut self, prefix: Option<String>, cx: &mut Context<Self>) {
        let current = self
            .ctx
            .settings
            .read(cx)
            .view()
            .map(|a| a.git.branch_prefix);
        if current.is_none() || current == Some(prefix.clone()) {
            return;
        }
        self.save(move |a| a.git.branch_prefix = prefix.clone(), cx);
    }

    fn pick_mode(&mut self, m: Mode, cx: &mut Context<Self>) {
        let prefix = match m {
            Mode::Default => None,
            Mode::Github => match self.gh_prefix(cx) {
                Some(p) => Some(p),
                None => return,
            },
            Mode::Custom => Some(self.custom.read(cx).text(cx)),
        };
        self.set_prefix(prefix, cx);
    }

    /// Sends the rows when every one is valid and they differ from what's stored.
    fn commit(&mut self, cx: &mut Context<Self>) {
        if row_errors(&self.rows)
            .iter()
            .any(|(l, p)| l.is_some() || p.is_some())
        {
            return;
        }
        let records: Vec<BranchPrefix> = self.rows.iter().map(Row::record).collect();
        let stored = self
            .ctx
            .settings
            .read(cx)
            .view()
            .map(|a| a.git.prefixes.unwrap_or_default());
        if stored.is_none() || stored.as_ref() == Some(&records) {
            return;
        }
        self.last_sent = Some(records.clone());
        self.save(
            move |a| a.git.prefixes = (!records.is_empty()).then(|| records.clone()),
            cx,
        );
    }

    fn inputs(
        &self,
        values: &Row,
        on: impl Fn(&mut Self, &InputEvent, &mut Context<Self>) + Clone + 'static,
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
                cx.subscribe(f, move |this, _, e: &InputEvent, cx| on(this, e, cx))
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
            move |this, e, cx| {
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
                    InputEvent::Blur => this.commit(cx),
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

    /// Commits, and leaves editing unless the row is invalid.
    fn done(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.editing.as_ref().map(|(i, _)| *i) else {
            return;
        };
        self.commit(cx);
        let errors = row_errors(&self.rows);
        if errors
            .get(i)
            .is_none_or(|(l, p)| l.is_none() && p.is_none())
        {
            self.editing = None;
        }
        cx.notify();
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
            |this, e, cx| match e {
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
                .then(|| "Another branch type already uses this prefix.".to_string())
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
        if !self.can_add(&row) || self.ctx.settings.read(cx).pending() > 0 {
            return;
        }
        let rows = self.rows.iter().cloned().chain([row]).collect();
        self.adding = None;
        self.change(rows, cx);
    }

    fn radio(
        &self,
        m: Mode,
        label: String,
        enabled: bool,
        selected: bool,
        cx: &App,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let id: SharedString = format!("settings:git:prefix:{}", m.id()).into();
        let this = self.this.clone();
        tracked(
            id.clone(),
            div()
                .id(ElementId::Name(id))
                .relative()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .typed(Type::Body)
                .text_color(if enabled { t.ink } else { t.ink_dim })
                .child(
                    div()
                        .size(zpx(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { t.accent } else { t.edge })
                        .when(selected, |el| {
                            el.child(div().size(zpx(8.0)).rounded_full().bg(t.accent))
                        }),
                )
                .child(label)
                .when(enabled, |el| {
                    el.cursor_pointer().on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.pick_mode(m, cx));
                    })
                }),
        )
    }

    fn act(&self, f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> Click {
        let this = self.this.clone();
        click(move |window, cx| {
            let _ = this.update(cx, |this, cx| f(this, window, cx));
        })
    }

    fn input(
        id: String,
        input: &Entity<InputState>,
        width: Option<f32>,
        window: &Window,
        cx: &App,
    ) -> Div {
        tracked(
            id,
            div()
                .relative()
                .map(|el| match width {
                    Some(w) => el.w(zpx(w)).flex_none(),
                    None => el.flex_1().min_w_0(),
                })
                .child(ui::input(input, window, cx)),
        )
    }

    fn render_types(&self, disabled: bool, window: &Window, cx: &App) -> Div {
        let t = tokens(cx);
        let empty = self.rows.is_empty() && self.adding.is_none();
        let errors = row_errors(&self.rows);
        let cell = |w: Option<f32>| {
            div().px(zpx(10.0)).truncate().map(|el| match w {
                Some(w) => el.w(zpx(w)).flex_none(),
                None => el.flex_1().min_w_0(),
            })
        };
        let last = self.rows.len().saturating_sub(1);
        let rows = self.rows.iter().enumerate().map(|(i, row)| {
            let editing = self.editing.as_ref().filter(|(at, _)| *at == i);
            let (label_err, prefix_err) = errors[i].clone();
            let key = |what: &str| format!("settings:git:types:{i}:{what}");
            let fields: Div = match editing {
                Some((_, inputs)) => div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(zpx(8.0))
                    .child(Self::input(
                        key("label"),
                        &inputs.fields[0],
                        Some(128.0),
                        window,
                        cx,
                    ))
                    .child(Self::input(
                        key("prefix"),
                        &inputs.fields[1],
                        Some(112.0),
                        window,
                        cx,
                    ))
                    .child(Self::input(
                        key("keywords"),
                        &inputs.fields[2],
                        None,
                        window,
                        cx,
                    ))
                    .child(ui::button(
                        key("done"),
                        "Done",
                        disabled,
                        self.act(|this, _, cx| this.done(cx)),
                        cx,
                    )),
                None => div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(zpx(8.0))
                    .items_center()
                    .child(
                        cell(Some(128.0))
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child(row.label.clone()),
                    )
                    .child(
                        cell(Some(112.0))
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .child(row.prefix.clone()),
                    )
                    .child(cell(None).typed(Type::Body).text_color(t.ink_dim).child(
                        if row.keywords.is_empty() {
                            "—".to_string()
                        } else {
                            row.keywords.clone()
                        },
                    ))
                    .child(ui::button(
                        key("edit"),
                        "Edit",
                        disabled,
                        self.act(move |this, window, cx| this.edit(i, window, cx)),
                        cx,
                    )),
            };
            let swap = move |delta: isize| {
                move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    let Some(j) = i.checked_add_signed(delta).filter(|j| *j < this.rows.len())
                    else {
                        return;
                    };
                    let mut rows = this.rows.clone();
                    rows.swap(i, j);
                    this.change(rows, cx);
                }
            };
            let message = label_err.or(prefix_err);
            div()
                .flex()
                .flex_col()
                .gap(zpx(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(4.0))
                        .child(fields)
                        .child(ui::icon_button(
                            key("up"),
                            Key::ArrowUp,
                            disabled || i == 0,
                            self.act(swap(-1)),
                            cx,
                        ))
                        .child(ui::icon_button(
                            key("down"),
                            Key::ArrowDown,
                            disabled || i == last,
                            self.act(swap(1)),
                            cx,
                        ))
                        .child(ui::icon_button(
                            key("remove"),
                            Key::Close,
                            disabled,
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
                .children(message.map(|m| div().pl(zpx(4.0)).child(ui::note(m, true, cx))))
        });
        let adding = self.adding.as_ref().map(|inputs| {
            let row = inputs.values(cx);
            let ready = self.can_add(&row) && !disabled;
            let key = |what: &str| format!("settings:git:types:new:{what}");
            div()
                .flex()
                .flex_col()
                .gap(zpx(4.0))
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
                        .child(Self::input(
                            key("label"),
                            &inputs.fields[0],
                            Some(128.0),
                            window,
                            cx,
                        ))
                        .child(Self::input(
                            key("prefix"),
                            &inputs.fields[1],
                            Some(112.0),
                            window,
                            cx,
                        ))
                        .child(Self::input(
                            key("keywords"),
                            &inputs.fields[2],
                            None,
                            window,
                            cx,
                        ))
                        .child(ui::icon_button(
                            key("cancel"),
                            Key::Close,
                            false,
                            self.act(|this, _, cx| {
                                this.adding = None;
                                cx.notify();
                            }),
                            cx,
                        ))
                        .child(ui::icon_button(
                            key("confirm"),
                            Key::Add,
                            !ready,
                            self.act(|this, _, cx| this.confirm_add(cx)),
                            cx,
                        )),
                )
                .children(
                    self.add_error(&row)
                        .map(|m| div().pl(zpx(4.0)).child(ui::note(m, true, cx))),
                )
        });
        let label = |text: &'static str, w: Option<f32>| {
            cell(w).typed(Type::Label).text_color(t.ink_dim).child(text)
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .py(zpx(14.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(12.0))
                    .child(
                        div()
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child("Branch types"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .when(empty, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(zpx(6.0))
                                        .typed(Type::Ui)
                                        .text_color(t.ink_dim)
                                        .child(
                                            div()
                                                .size(zpx(6.0))
                                                .rounded_full()
                                                .bg(t.ink_dim.opacity(0.6)),
                                        )
                                        .child("Built-in types"),
                                )
                            })
                            .child(
                                ui::icon_button(
                                    "settings:git:types:add",
                                    Key::Add,
                                    disabled || self.adding.is_some(),
                                    self.act(|this, window, cx| this.open_add(window, cx)),
                                    cx,
                                )
                                .size(zpx(32.0)),
                            ),
                    ),
            )
            .when(empty, |el| {
                el.child(
                    ui::card_desc(
                        "Picking one replaces the prefix above for that workstream.",
                        cx,
                    )
                    .mb(zpx(12.0)),
                )
            })
            .when(!empty, |el| {
                el.child(
                    div()
                        .flex()
                        .gap(zpx(8.0))
                        .child(label("LABEL", Some(128.0)))
                        .child(label("PREFIX", Some(112.0)))
                        .child(label("KEYWORDS", None)),
                )
                .children(rows)
                .children(adding)
            })
    }

    fn switch(
        &self,
        id: &str,
        on: bool,
        set: fn(&mut GitSettings, bool),
        cx: &App,
    ) -> gpui::Stateful<Div> {
        let settings = self.ctx.settings.clone();
        ui::switch(
            format!("settings:git:{id}"),
            on,
            false,
            click(move |_, cx| {
                settings.update(cx, |s, cx| s.save(move |a| set(&mut a.git, !on), cx))
            }),
            cx,
        )
    }
}

impl Render for Git {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return div();
        };
        let error = store.error.as_ref().map(|e| e.message.clone());
        let disabled = store.pending() > 0;
        let git = &a.git;
        let username = self.username.read(cx);
        let login = username.last().cloned().flatten();
        let gh = login.as_ref().map(|l| format!("{l}/"));
        let current = mode(git, gh.as_deref());
        let gh_label = match &login {
            Some(l) => format!("GitHub username ({l})"),
            None if username.last().is_none() && username.error().is_none() => {
                "GitHub username (detecting…)".into()
            }
            None => "GitHub username (unavailable, run gh auth login)".into(),
        };
        let effective = git
            .branch_prefix
            .clone()
            .unwrap_or_else(|| DEFAULT_BRANCH_PREFIX.into());
        let prefix = div()
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .py(zpx(14.0))
            .child(
                div()
                    .mb(zpx(2.0))
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child("Branch name prefix"),
            )
            .child(self.radio(
                Mode::Default,
                format!("Default ({DEFAULT_BRANCH_PREFIX})"),
                true,
                current == Mode::Default,
                cx,
            ))
            .child(self.radio(
                Mode::Github,
                gh_label,
                gh.is_some(),
                current == Mode::Github,
                cx,
            ))
            .child(self.radio(
                Mode::Custom,
                "Custom".into(),
                true,
                current == Mode::Custom,
                cx,
            ))
            .child(
                div()
                    .pl(zpx(24.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(ui::field("settings:git:prefix-custom", &self.custom, 320.0))
                    .child(
                        div()
                            .flex()
                            .gap(zpx(4.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child("Preview:")
                            .child(
                                div()
                                    .typed(Type::Meta)
                                    .text_color(t.ink)
                                    .child(format!("{effective}{SAMPLE_SLUG}")),
                            ),
                    ),
            );
        div().child(
            ui::card(cx)
                .child(ui::card_title("Git", cx).mb(zpx(12.0)))
                .children(error.map(|e| div().mb(zpx(12.0)).child(ui::note(e, true, cx))))
                .child(
                    ui::rows(
                        [
                            prefix.into_any_element(),
                            self.render_types(disabled, window, cx).into_any_element(),
                            ui::row(
                                "Delete branch on archive",
                                Some("Only branches Hyprlayer created."),
                                self.switch(
                                    "delete-branch-on-archive",
                                    git.delete_branch_on_archive,
                                    |g, v| g.delete_branch_on_archive = v,
                                    cx,
                                ),
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Archive on merge",
                                Some("Triggered by the pull request merging, not a local merge."),
                                self.switch(
                                    "archive-on-merge",
                                    git.archive_on_merge,
                                    |g, v| g.archive_on_merge = v,
                                    cx,
                                ),
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Automerge",
                                Some("Merges the pull request once required checks pass. The repo must allow auto-merge."),
                                self.switch("automerge", git.automerge, |g, v| g.automerge = v, cx),
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Prune ignored files on archive",
                                Some("Files in worktree.copy (e.g. .env) are kept."),
                                self.switch(
                                    "prune-ignored-on-archive",
                                    git.prune_ignored_on_archive,
                                    |g, v| g.prune_ignored_on_archive = v,
                                    cx,
                                ),
                                cx,
                            )
                            .into_any_element(),
                        ],
                        cx,
                    ),
                ),
        )
    }
}

impl Tab for Git {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return Value::Null;
        };
        let git = &a.git;
        let username = self.username.read(cx);
        let gh = self.gh_prefix(cx);
        let row = |r: &Row| json!({ "label": r.label, "prefix": r.prefix, "keywords": r.keywords });
        json!({
            "prefix": {
                "mode": mode(git, gh.as_deref()).id(),
                "stored": git.branch_prefix,
                "custom": self.custom.read(cx).dump(cx),
                "preview": format!("{}{SAMPLE_SLUG}", git.branch_prefix.as_deref().unwrap_or(DEFAULT_BRANCH_PREFIX)),
            },
            "github": {
                "username": username.last().cloned().flatten(),
                "loaded": username.last().is_some(),
                "error": username.error().map(|e| &e.message),
            },
            "types": {
                "stored": git.prefixes.as_ref().map(|p| p.iter().map(|b| json!({
                    "label": b.label, "prefix": b.prefix, "keywords": b.keywords,
                })).collect::<Vec<_>>()),
                "rows": self.rows.iter().map(row).collect::<Vec<_>>(),
                "errors": row_errors(&self.rows).into_iter().map(|(l, p)| json!({ "label": l, "prefix": p })).collect::<Vec<_>>(),
                "editing": self.editing.as_ref().map(|(i, inputs)| json!({ "index": i, "values": row(&inputs.values(cx)) })),
                "adding": self.adding.as_ref().map(|inputs| {
                    let r = inputs.values(cx);
                    json!({ "values": row(&r), "error": self.add_error(&r), "ready": self.can_add(&r) })
                }),
            },
            "deleteBranchOnArchive": git.delete_branch_on_archive,
            "archiveOnMerge": git.archive_on_merge,
            "automerge": git.automerge,
            "pruneIgnoredOnArchive": git.prune_ignored_on_archive,
            "saving": store.pending() > 0,
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}
