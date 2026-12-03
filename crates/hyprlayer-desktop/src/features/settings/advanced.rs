//! Advanced (`AdvancedSettings.tsx`): multiplexer mode and its engines, agents persisting across
//! restarts, and developer tools. Each multiplexer write sends the whole resolved object, as
//! `patchMux` does.

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, Window,
};
use gpui_component::input::InputState;
use gpui_component::WindowExt as _;
use hyprlayer_core::settings::{Engine, MultiplexerSettings, DEFAULT_ENGINE_ID};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::ui::{self, click, pick, Choice};
use super::{Ctx, Tab};

/// The Add CLI dialog's fields, kept until the engine they describe is saved.
struct Draft {
    label: Entity<InputState>,
    command: Entity<InputState>,
    args: Entity<InputState>,
}

impl Draft {
    fn text(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }
}

pub struct Advanced {
    ctx: Ctx,
    this: WeakEntity<Self>,
    draft: Option<Draft>,
    /// The engine id whose save is in flight.
    adding: Option<String>,
}

/// `resolveMultiplexer`: stored engines with blanks filled, then any missing built-in.
pub(crate) fn resolved(m: &MultiplexerSettings) -> MultiplexerSettings {
    let builtins = Engine::builtins();
    let stored: Vec<Engine> = if m.engines.is_empty() {
        builtins.clone()
    } else {
        m.engines
            .iter()
            .filter(|e| !e.id.is_empty())
            .map(|e| Engine {
                label: if e.label.is_empty() {
                    e.id.clone()
                } else {
                    e.label.clone()
                },
                glyph: if e.glyph.is_empty() {
                    "▸".into()
                } else {
                    e.glyph.clone()
                },
                accent_token: if e.accent_token.is_empty() {
                    "--color-accent".into()
                } else {
                    e.accent_token.clone()
                },
                ..e.clone()
            })
            .collect()
    };
    let missing: Vec<Engine> = builtins
        .into_iter()
        .filter(|b| !stored.iter().any(|e| e.id == b.id))
        .collect();
    let engines = stored.into_iter().chain(missing).collect();
    MultiplexerSettings {
        engines,
        ..m.clone()
    }
}

impl Advanced {
    pub fn new(ctx: &Ctx, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&ctx.settings, |this: &mut Self, _, cx| {
            this.settle(cx);
            cx.notify();
        })
        .detach();
        Self {
            ctx: ctx.clone(),
            this: cx.weak_entity(),
            draft: None,
            adding: None,
        }
    }

    /// Clears the draft once its engine is stored; a failed save keeps it for another try.
    fn settle(&mut self, cx: &App) {
        let store = self.ctx.settings.read(cx);
        let Some(id) = self.adding.as_ref().filter(|_| store.pending() == 0) else {
            return;
        };
        let landed = store
            .view()
            .is_some_and(|s| s.multiplexer.engines.iter().any(|e| &e.id == id));
        if landed {
            self.draft = None;
        }
        self.adding = None;
    }

    fn mux(&self, change: impl Fn(&mut MultiplexerSettings) + 'static, cx: &mut App) {
        self.ctx.settings.update(cx, |s, cx| {
            s.save(
                move |a| {
                    let mut m = resolved(&a.multiplexer);
                    change(&mut m);
                    a.multiplexer = m;
                },
                cx,
            )
        });
    }

    fn open_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let d = self.draft.get_or_insert_with(|| {
            let mut input = |placeholder: &str| {
                let placeholder = placeholder.to_string();
                cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
            };
            Draft {
                label: input("My CLI"),
                command: input("my-cli"),
                args: input("--flag value"),
            }
        });
        let (label, command, args) = (d.label.clone(), d.command.clone(), d.args.clone());
        let this = self.this.clone();
        let focus = std::rc::Rc::new(std::cell::Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if focus.replace(false) {
                label.read(cx).focus_handle(cx).focus(window, cx);
            }
            let t = tokens(cx);
            let ready = !Draft::text(&command, cx).trim().is_empty();
            let field = |name: &'static str, id: &'static str, input: &Entity<InputState>| {
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(4.0))
                    .child(div().typed(Type::Label).text_color(t.ink_dim).child(name))
                    .child(tracked(
                        id,
                        div().relative().child(ui::input(input, window, cx)),
                    ))
            };
            let this = this.clone();
            sized(dialog, Size::Md, window)
                .title("Add a CLI engine")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(zpx(12.0))
                        .child(field("Name", "settings:advanced:engine-add:name", &label))
                        .child(field(
                            "Command",
                            "settings:advanced:engine-add:command",
                            &command,
                        ))
                        .child(field(
                            "Arguments",
                            "settings:advanced:engine-add:args",
                            &args,
                        )),
                )
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "settings:advanced:engine-add:cancel",
                            button(
                                "settings:advanced:engine-add:cancel",
                                "Cancel",
                                Variant::Subtle,
                                cx,
                            )
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                        ))
                        .child(tracked(
                            "settings:advanced:engine-add:submit",
                            button(
                                "settings:advanced:engine-add:submit",
                                "Add",
                                Variant::Primary,
                                cx,
                            )
                            .when(!ready, |b| b.opacity(0.5).cursor_default())
                            .on_click({
                                let command = command.clone();
                                move |_, w, cx| {
                                    if Draft::text(&command, cx).trim().is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = this.update(cx, |this, cx| this.add(cx));
                                }
                            }),
                        )),
                )
        });
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.draft else {
            return;
        };
        let command = Draft::text(&d.command, cx).trim().to_string();
        if command.is_empty() || self.adding.is_some() {
            return;
        }
        let label = Draft::text(&d.label, cx).trim().to_string();
        let args = Draft::text(&d.args, cx);
        let engine = Engine {
            id: uuid::Uuid::new_v4().to_string(),
            label: if label.is_empty() {
                command.clone()
            } else {
                label
            },
            glyph: "▸".into(),
            accent_token: "--color-accent".into(),
            args: args.split_whitespace().map(str::to_string).collect(),
            command,
            enabled: true,
            builtin: false,
        };
        self.adding = Some(engine.id.clone());
        self.mux(move |m| m.engines.push(engine.clone()), cx);
        cx.notify();
    }

    fn chip(&self, engine: &Engine, cx: &App) -> impl IntoElement {
        let t = tokens(cx);
        let id = engine.id.clone();
        let toggle: SharedString = format!("settings:advanced:engine:{id}").into();
        let remove: SharedString = format!("settings:advanced:engine:{id}:remove").into();
        let on = engine.enabled;
        let (flip, drop) = (self.this.clone(), self.this.clone());
        let (flip_id, drop_id) = (id.clone(), id);
        div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .h(zpx(26.0))
            .px(zpx(8.0))
            .rounded(zpx(4.0))
            .border_1()
            .border_color(if on { t.edge } else { t.edge.opacity(0.6) })
            .when(on, |el| el.bg(t.panel_2))
            .typed(Type::Ui)
            .text_color(if on { t.ink } else { t.ink_dim })
            .child(engine.glyph.clone())
            .child(tracked(
                toggle.clone(),
                div()
                    .id(ElementId::Name(toggle))
                    .relative()
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .child(engine.label.clone())
                    .on_click(move |_, _, cx| {
                        let id = flip_id.clone();
                        let _ = flip.update(cx, |this, cx| {
                            this.mux(
                                move |m| {
                                    if let Some(e) = m.engines.iter_mut().find(|e| e.id == id) {
                                        e.enabled = !on;
                                    }
                                },
                                cx,
                            )
                        });
                    }),
            ))
            .when(on, |el| {
                el.child(
                    div()
                        .text_color(t.accent)
                        .child(icon(Key::Check, IconSize::Xs)),
                )
            })
            .when(!engine.builtin, |el| {
                el.child(tracked(
                    remove.clone(),
                    div()
                        .id(ElementId::Name(remove))
                        .relative()
                        .cursor_pointer()
                        .text_color(t.ink_dim)
                        .hover(move |s| s.text_color(t.bad_ink))
                        .child(icon(Key::Close, IconSize::Xs))
                        .on_click(move |_, _, cx| {
                            let id = drop_id.clone();
                            let _ = drop.update(cx, |this, cx| {
                                this.mux(
                                    move |m| {
                                        m.engines.retain(|e| e.id != id);
                                        if m.default_engine_id == id {
                                            m.default_engine_id = m
                                                .engines
                                                .iter()
                                                .find(|e| e.enabled)
                                                .map_or(DEFAULT_ENGINE_ID.into(), |e| e.id.clone());
                                        }
                                    },
                                    cx,
                                )
                            });
                        }),
                ))
            })
    }

    fn switch(
        &self,
        id: &str,
        on: bool,
        set: impl Fn(&mut MultiplexerSettings, bool) + 'static,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let this = self.this.clone();
        let set = std::rc::Rc::new(set);
        ui::switch(
            format!("settings:advanced:{id}"),
            on,
            false,
            click(move |_, cx| {
                let set = set.clone();
                let _ = this.update(cx, |this, cx| this.mux(move |m| set(m, !on), cx));
            }),
            cx,
        )
    }
}

impl Render for Advanced {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.ctx.settings.read(cx);
        let Some(settings) = store.view() else {
            return div();
        };
        let error = store.error.as_ref().map(|e| e.message.clone());
        let m = resolved(&settings.multiplexer);
        let mac = cfg!(target_os = "macos");

        let header = div()
            .flex()
            .items_center()
            .gap(zpx(12.0))
            .p(zpx(16.0))
            .child(
                div()
                    .size(zpx(36.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(8.0))
                    .bg(t.accent.opacity(0.15))
                    .text_color(t.accent)
                    // Lucide's layout-grid isn't embedded.
                    .child(icon(Key::Home, IconSize::Md)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(4.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(ui::card_title("Multiplexer mode", cx))
                            .child(
                                div()
                                    .px(zpx(6.0))
                                    .py(zpx(2.0))
                                    .rounded(zpx(4.0))
                                    .border_1()
                                    .border_color(t.accent.opacity(0.3))
                                    .typed(Type::Tag)
                                    .text_color(t.accent)
                                    .child("ADVANCED"),
                            ),
                    )
                    .child(ui::card_desc(
                        "Run agents as native CLIs in their own persistent PTYs. With this on, a new agent tab launches a CLI instead of the native chat. The + on the agent tab strip lets you choose which.",
                        cx,
                    )
                    .max_w(zpx(576.0))),
            )
            .child(self.switch("multiplexer", m.enabled, |m, v| m.enabled = v, cx));

        let panel = m.enabled.then(|| {
            let this = self.this.clone();
            let add = tracked(
                "settings:advanced:engine-add",
                div()
                    .id("settings:advanced:engine-add")
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(4.0))
                    .h(zpx(26.0))
                    .px(zpx(8.0))
                    .rounded(zpx(4.0))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .child(icon(Key::Add, IconSize::Xs))
                    .child("Add CLI…")
                    .on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.open_add(window, cx));
                    }),
            );
            let engines = div()
                .flex()
                .items_start()
                .justify_between()
                .gap(zpx(16.0))
                .py(zpx(14.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(zpx(2.0))
                        .child(
                            div()
                                .typed(Type::Body)
                                .text_color(t.ink)
                                .child("Available engines"),
                        )
                        .child(ui::copy("Which CLIs appear in the + menu.", cx)),
                )
                .child(
                    div()
                        .max_w(gpui::relative(0.6))
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap(zpx(6.0))
                        .children(m.engines.iter().map(|e| self.chip(e, cx)))
                        .child(add),
                );
            let defaults: Vec<Choice> = m
                .engines
                .iter()
                .filter(|e| e.enabled)
                .map(|e| Choice::new(e.id.clone(), e.label.clone()))
                .collect();
            let (current, this) = (m.default_engine_id.clone(), self.this.clone());
            let default_engine = ui::select(
                "settings:advanced:default-engine",
                &m.default_engine_id,
                defaults,
                false,
                &self.ctx.menus,
                pick(move |v, _, cx| {
                    if v == current {
                        return;
                    }
                    let v = v.to_string();
                    let _ = this.update(cx, |this, cx| {
                        this.mux(move |m| m.default_engine_id = v.clone(), cx)
                    });
                }),
                cx,
            );
            let (in_cli, this) = (m.actions_in_cli, self.this.clone());
            let actions = ui::select(
                "settings:advanced:actions-in",
                if in_cli { "cli" } else { "chat" },
                vec![
                    Choice::new("cli", "Default engine"),
                    Choice::new("chat", "Native chat"),
                ],
                false,
                &self.ctx.menus,
                pick(move |v, _, cx| {
                    let next = v == "cli";
                    if next == in_cli {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.mux(move |m| m.actions_in_cli = next, cx)
                    });
                }),
                cx,
            );
            div()
                .px(zpx(16.0))
                .border_t_1()
                .border_color(t.accent.opacity(0.2))
                .child(ui::rows(
                    [
                        engines.into_any_element(),
                        ui::row(
                            "Default engine",
                            Some(if mac {
                                "What a new agent tab launches with (⌘T)."
                            } else {
                                "What a new agent tab launches with (Ctrl+T)."
                            }),
                            default_engine.min_w(zpx(176.0)),
                            cx,
                        )
                        .into_any_element(),
                        ui::row(
                            "Commit, Ship and other app actions open in",
                            None,
                            actions.min_w(zpx(176.0)),
                            cx,
                        )
                        .into_any_element(),
                        ui::row(
                            "Notify when an agent is blocked",
                            Some(
                                "Badge the tab + system notification when a CLI needs your input.",
                            ),
                            self.switch(
                                "notify-on-blocked",
                                m.notify_on_blocked,
                                |m, v| m.notify_on_blocked = v,
                                cx,
                            ),
                            cx,
                        )
                        .into_any_element(),
                    ],
                    cx,
                ))
        });
        let mux = div()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.accent.opacity(0.4))
            .bg(t.accent.opacity(0.05))
            .child(header)
            .children(panel);

        let settings_entity = self.ctx.settings.clone();
        let dev_tools = settings.dev_tools;
        div()
            .flex()
            .flex_col()
            .gap(zpx(14.0))
            .children(error.map(|e| ui::note(e, true, cx)))
            .child(mux)
            .child(
                ui::card(cx).child(ui::rows(
                    [
                        ui::row(
                            "Persist agents across restarts",
                            None,
                            self.switch(
                                "persist-across-restarts",
                                m.persist_across_restarts,
                                |m, v| m.persist_across_restarts = v,
                                cx,
                            ),
                            cx,
                        )
                        .into_any_element(),
                        ui::row(
                            "Developer tools",
                            Some("Web inspector, PTY byte log, IPC trace."),
                            ui::switch(
                                "settings:advanced:dev-tools",
                                dev_tools,
                                false,
                                click(move |_, cx| {
                                    settings_entity.update(cx, |s, cx| {
                                        s.save(move |a| a.dev_tools = !dev_tools, cx)
                                    })
                                }),
                                cx,
                            ),
                            cx,
                        )
                        .into_any_element(),
                        ui::row(
                            "Logs",
                            Some("App and server logs. Diagnostics mask home paths."),
                            div()
                                .flex()
                                .gap(zpx(8.0))
                                .child(ui::button(
                                    "settings:advanced:reveal-logs",
                                    "Reveal logs",
                                    false,
                                    click(|_, cx| crate::features::system::reveal_logs(cx)),
                                    cx,
                                ))
                                .child(ui::button(
                                    "settings:advanced:copy-diagnostics",
                                    "Copy diagnostics",
                                    false,
                                    click(|_, cx| crate::features::system::copy_diagnostics(cx)),
                                    cx,
                                )),
                            cx,
                        )
                        .into_any_element(),
                    ],
                    cx,
                )),
            )
    }
}

impl Tab for Advanced {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let Some(settings) = store.view() else {
            return Value::Null;
        };
        let m = resolved(&settings.multiplexer);
        json!({
            "multiplexer": m.enabled,
            "engines": m.engines.iter().map(|e| json!({
                "id": e.id,
                "label": e.label,
                "command": e.command,
                "args": e.args,
                "enabled": e.enabled,
                "builtin": e.builtin,
            })).collect::<Vec<_>>(),
            "defaultEngine": m.default_engine_id,
            "actionsIn": if m.actions_in_cli { "cli" } else { "chat" },
            "notifyOnBlocked": m.notify_on_blocked,
            "persistAcrossRestarts": m.persist_across_restarts,
            "devTools": settings.dev_tools,
            "draft": self.draft.as_ref().map(|d| json!({
                "label": Draft::text(&d.label, cx),
                "command": Draft::text(&d.command, cx),
                "args": Draft::text(&d.args, cx),
            })),
            "adding": self.adding,
            "saving": store.pending() > 0,
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}
