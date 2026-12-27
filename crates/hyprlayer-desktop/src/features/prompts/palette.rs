//! `PromptPalette.tsx`: `prompts.palette`'s overlay. Search, arrows and enter pick a row; the
//! shell runs it, so a run outlives the palette.

use std::sync::Arc;

use gpui::Focusable as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use gpui_component::Sizable as _;
use gpui_component::input::{InputEvent, InputState};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::gitops::WorktreeGitStatus;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::WorktreeMode;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::input::Input;
use hyprlayer_ui::kbd::kbd;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::model::{
    BUILTIN_PROMPTS, BuiltinId, effective_builtin_body, effective_custom_body, first_line,
    is_runnable,
};
use super::{PromptContext, chord};
use crate::features::changes::{self, ship};
use crate::query::{Query, fetch};
use crate::services::Services;

/// What the palette asks of the shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteEvent {
    Close,
    /// "Manage prompts…": the Workshop's Prompts section.
    ManagePrompts,
    /// A custom prompt by id, in the palette's workstream.
    Run(String),
    /// `ws.commit` or `ws.ship`, which their own handlers run.
    Builtin(BuiltinId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Pick {
    Builtin(BuiltinId),
    Custom(String),
    Manage,
}

#[derive(Clone, Debug)]
struct Row {
    key: String,
    pick: Pick,
    name: String,
    desc: String,
    chord: Option<String>,
    disabled: Option<SharedString>,
}

/// `useWorkstreamGitActions`' reasons Commit and Ship are off.
#[derive(Clone, Debug)]
struct Gates {
    commit: Option<SharedString>,
    ship: Option<SharedString>,
}

const NO_COMMIT: &str = "Nothing to commit right now";
const NO_SHIP: &str = "Nothing to ship right now";

const MANAGE: &str = "prompts-palette:manage";

pub struct PromptPalette {
    pub services: Services,
    pub context: PromptContext,
    input: Entity<InputState>,
    index: usize,
    scroll: ScrollHandle,
    /// The palette's own read: the changes panel keeps its count private.
    status: Option<Entity<Query<String, WorktreeGitStatus>>>,
    /// Read at the last render: the Ship gate reads `Navigation`, which a dump may be updating.
    gates: Gates,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for PromptPalette {}

fn mac() -> bool {
    cfg!(target_os = "macos")
}

impl PromptPalette {
    pub fn new(
        services: Services,
        context: PromptContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Run a prompt…"));
        input.read(cx).focus_handle(cx).focus(window, cx);
        let typed = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    this.index = 0;
                    this.scroll.scroll_to_item(0);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.choose(cx),
                _ => {}
            },
        );
        let settings = cx.observe(&services.settings, |_, _, cx| cx.notify());
        let status = context
            .workstream
            .as_ref()
            .filter(|w| w.item.worktree_mode != WorktreeMode::Folder)
            .map(|w| {
                let read = fetch(|c: Arc<RpcClient>, ws: String| async move {
                    c.worktree_git_status(ws).await
                });
                services.query(w.item.id.clone(), &[], read, cx)
            });
        let read = status
            .as_ref()
            .map(|status| cx.observe(status, |_, _, cx| cx.notify()));
        // A route change drops the palette without `close_overlay`; its field must not keep focus
        // on nothing, or the shell's chords stop reaching it.
        let release = cx.on_release_in(window, |this, window, cx| {
            if this.input.read(cx).focus_handle(cx).is_focused(window) {
                window.blur(cx);
            }
        });
        Self {
            services,
            context,
            input,
            index: 0,
            scroll: ScrollHandle::new(),
            status,
            gates: Gates {
                commit: Some(NO_COMMIT.into()),
                ship: Some(NO_SHIP.into()),
            },
            _subscriptions: [typed, settings, release].into_iter().chain(read).collect(),
        }
    }

    pub fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_lowercase()
    }

    fn rows(&self, cx: &App) -> Vec<Row> {
        let settings = self.services.settings.read(cx).view().unwrap_or_default();
        rows(&settings, &self.context, &self.query(cx), &self.gates)
    }

    fn read_gates(&self, cx: &App) -> Gates {
        let ws = self
            .context
            .workstream
            .as_ref()
            .map_or("", |w| w.item.id.as_str());
        let changed = self
            .status
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .map_or(0, |s| s.staged.len() + s.unstaged.len());
        let ship = changes::ship_for(ws, cx).map(|(_, gate)| gate);
        Gates {
            commit: (changed == 0 || ship::shipping(ws, cx)).then(|| NO_COMMIT.into()),
            ship: match ship {
                Some(gate) => {
                    let open = gate.open();
                    gate.blocked
                        .map(SharedString::from)
                        .or_else(|| (!open).then(|| NO_SHIP.into()))
                }
                None => Some(NO_SHIP.into()),
            },
        }
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.rows(cx).len();
        if n == 0 {
            return;
        }
        self.index = (self.index as isize + delta).rem_euclid(n as isize) as usize;
        self.scroll.scroll_to_item(self.index);
        cx.notify();
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        if let Some(row) = rows.get(self.index.min(rows.len().saturating_sub(1))) {
            self.select(row.clone(), cx);
        }
    }

    fn select(&mut self, row: Row, cx: &mut Context<Self>) {
        if row.disabled.is_some() {
            return;
        }
        cx.emit(match row.pick {
            Pick::Builtin(id) => PaletteEvent::Builtin(id),
            Pick::Custom(id) => PaletteEvent::Run(id),
            Pick::Manage => PaletteEvent::ManagePrompts,
        });
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" => self.step(-1, cx),
            "down" => self.step(1, cx),
            "escape" => cx.emit(PaletteEvent::Close),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub fn dump(&self, cx: &App) -> Value {
        let tab = self.context.tab.as_ref();
        let rows = self.rows(cx);
        json!({
            "kind": "prompts",
            "workstream": self.context.workstream.as_ref().map(|w| &w.item.id),
            "tab": tab.map(|t| json!({ "kind": t.spec.kind, "key": t.spec.key })),
            "query": self.input.read(cx).value(),
            "active": rows.get(self.index.min(rows.len().saturating_sub(1))).map(|r| &r.key),
            "rows": rows.iter().map(|r| json!({
                "key": r.key,
                "name": r.name,
                "chord": r.chord,
                "disabled": r.disabled.as_deref(),
            })).collect::<Vec<_>>(),
        })
    }

    fn render_row(&self, i: usize, row: &Row, active: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = if row.pick == Pick::Manage {
            MANAGE.to_string()
        } else {
            format!("prompts-palette:row:{}", row.key)
        };
        let (glyph, tint) = match &row.pick {
            Pick::Builtin(BuiltinId::Commit) => (Key::Commit, t.accent),
            Pick::Builtin(BuiltinId::Ship) => (Key::PullRequest, t.accent),
            Pick::Custom(_) => (Key::Prompt, t.accent),
            Pick::Manage => (Key::Edit, t.ink_dim),
        };
        let picked = row.clone();
        let reason = row.disabled.clone();
        tracked(
            id.clone(),
            hyprlayer_ui::rows::row(
                SharedString::from(id),
                hyprlayer_ui::rows::Tier::Standard,
                cx,
            )
            .rounded(zpx(0.0))
            .px(zpx(16.0))
            .gap(zpx(8.0))
            .typed(Type::Body)
            .text_color(t.ink)
            .when(active, |el| el.bg(t.edge.opacity(0.6)))
            .when(reason.is_some(), |el| el.opacity(0.5))
            .when_some(reason, |el, reason| {
                el.tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered && this.index != i {
                    this.index = i;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.select(picked.clone(), cx)))
            .child(
                div()
                    .flex_none()
                    .text_color(tint)
                    .child(icon(glyph, Size::Sm)),
            )
            .child(
                div()
                    .flex_none()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(row.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim.opacity(0.7))
                    .child(row.desc.clone()),
            )
            .children(row.chord.as_ref().map(|c| {
                div()
                    .flex_none()
                    .rounded(zpx(4.0))
                    .bg(t.edge.opacity(0.6))
                    .px(zpx(6.0))
                    .py(zpx(2.0))
                    .typed(Type::Ui)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink_dim)
                    .child(chord::format(c, mac()))
            })),
        )
        .into_any_element()
    }
}

/// The rows for `query` (lowercased): built-ins, the custom prompts, then Manage.
fn rows(settings: &AppSettings, context: &PromptContext, query: &str, gates: &Gates) -> Vec<Row> {
    let ws = context.workstream.as_ref();
    let no_ws = ws
        .is_none()
        .then(|| SharedString::from("Open a workstream to run prompts"));
    let project = ws.map(|w| w.item.project_path.as_str());
    let hit = |name: &str, body: &str| {
        query.is_empty()
            || name.to_lowercase().contains(query)
            || body.to_lowercase().contains(query)
    };
    let overrides = &settings.keybindings.overrides;
    let folder = ws.is_some_and(|w| w.item.worktree_mode == WorktreeMode::Folder);
    let builtins = BUILTIN_PROMPTS.iter().filter(|_| !folder).filter_map(|b| {
        let body = effective_builtin_body(settings, b.id);
        hit(b.name, body).then(|| {
            let gate = match b.id {
                BuiltinId::Commit => &gates.commit,
                BuiltinId::Ship => &gates.ship,
            };
            Row {
                key: format!("builtin:{}", b.id.key()),
                pick: Pick::Builtin(b.id),
                name: b.name.into(),
                desc: b.description.into(),
                chord: chord::effective(overrides, b.command_id, mac()),
                disabled: no_ws.clone().or_else(|| gate.clone()),
            }
        })
    });
    let custom = settings.prompts.custom.iter().filter_map(|p| {
        let name = if p.name.is_empty() { "Prompt" } else { &p.name };
        let body = effective_custom_body(p, project);
        hit(name, body).then(|| {
            let empty = (!is_runnable(p, project)).then(|| "This prompt has no text yet".into());
            Row {
                key: format!("custom:{}", p.id),
                pick: Pick::Custom(p.id.clone()),
                name: name.into(),
                desc: first_line(body).into(),
                chord: p.chord.clone(),
                disabled: no_ws.clone().or(empty),
            }
        })
    });
    let manage = (query.is_empty() || "manage prompts".contains(query)).then(|| Row {
        key: "manage".into(),
        pick: Pick::Manage,
        name: "Manage prompts…".into(),
        desc: "Edit defaults, add custom prompts, assign shortcuts".into(),
        chord: None,
        disabled: None,
    });
    builtins.chain(custom).chain(manage).collect()
}

impl Render for PromptPalette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        self.gates = self.read_gates(cx);
        let rows = self.rows(cx);
        let active = self.index.min(rows.len().saturating_sub(1));
        let raw = self.input.read(cx).value();
        let list: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| self.render_row(i, row, i == active, cx))
            .collect();
        let empty = rows.is_empty().then(|| {
            div()
                .px(zpx(16.0))
                .py(zpx(32.0))
                .text_center()
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .child(format!("No prompts match “{raw}”."))
        });
        let footer_note = if self.context.workstream.is_some() {
            "Prompts run in the focused workstream"
        } else {
            "Open a workstream to run prompts"
        };
        div()
            .id("prompts-backdrop")
            .size_full()
            .flex()
            .items_start()
            .justify_center()
            .pt(window.viewport_size().height * 0.12)
            // `bg-surface/60 backdrop-blur-sm`: GPUI can't blur what is behind an element, and 80% leaves
            // the background the contrast the webview's scrim and blur leave (measured on both captures).
            .bg(t.surface.opacity(0.8))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Close)),
            )
            .child(tracked(
                "prompts-palette",
                div()
                    .id("prompts-palette")
                    .relative()
                    .w(zpx(576.0))
                    .h_auto()
                    .max_h(
                        window.viewport_size().height * 0.88
                            - zpx(16.0).to_pixels(window.rem_size()),
                    )
                    .overflow_hidden()
                    .rounded(zpx(8.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .shadow_2xl()
                    .flex()
                    .flex_col()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(Self::on_key))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .border_b_1()
                            .border_color(t.edge)
                            .px(zpx(16.0))
                            .py(zpx(12.0))
                            .child(
                                div()
                                    .text_color(t.ink_dim)
                                    .child(icon(Key::Prompt, Size::Md)),
                            )
                            .child(tracked(
                                "prompts-palette:input",
                                div().relative().flex_1().typed(Type::Body).child(
                                    // A bare `<input>` is one line tall; gpui-component's smallest is 20px.
                                    Input::new(&self.input)
                                        .appearance(false)
                                        .placeholder_alpha(0.5)
                                        .xsmall()
                                        .typed(Type::Body),
                                ),
                            ))
                            .child(kbd("esc", &t)),
                    )
                    .child(
                        div()
                            .id("prompts-palette-results")
                            .min_h_0()
                            .max_h(zpx(320.0))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .py(zpx(4.0))
                            .flex()
                            .flex_col()
                            .children(list)
                            .children(empty),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(12.0))
                            .border_t_1()
                            .border_color(t.edge)
                            .px(zpx(16.0))
                            .py(zpx(8.0))
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(4.0))
                                    .child(kbd("↑↓", &t))
                                    .child("navigate"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(4.0))
                                    .child(kbd("↵", &t))
                                    .child("run"),
                            )
                            .child(
                                div()
                                    .ml_auto()
                                    .text_color(t.ink_dim.opacity(0.6))
                                    .child(footer_note),
                            ),
                    ),
            ))
    }
}
