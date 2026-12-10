//! Ollama (`OllamaHarnessTab.tsx`): the server OpenCode reaches it on, which of its models the
//! composer offers, and their defaults. The endpoint, models and default go through their own
//! RPCs, which also rewrite OpenCode's provider config.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::providers::OllamaStatus;
use hyprlayer_core::settings::DEFAULT_OLLAMA_ENDPOINT;
use hyprlayer_ui::badge::{badge, Tone};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::super::binaries::BinaryCard;
use super::super::ui::{self, Choice};
use super::super::{Ctx, HarnessTab};
use super::{
    binary, commit_ship, commit_ship_dump, counted_title, error_note, installed, intro, link, on,
    on_pick, patch, primary, providers, query, query_dump, refresh_settings, Op,
};
use crate::query::Query;
use crate::settings_store as store;

const DOCS_URL: &str = "https://ollama.com";
const ID: &str = "settings:harness:ollama";

pub struct OllamaTab {
    ctx: Ctx,
    status: Entity<Query<(), OllamaStatus>>,
    /// The stored endpoint last seen; a change re-probes and resets the field.
    endpoint: Option<String>,
    url: Entity<InputState>,
    set_endpoint: Op,
    /// The selection shown until settings agree; `sent` is the one in flight.
    wanted: Option<Vec<String>>,
    sent: Option<Vec<String>>,
    models: Op,
    set_default: Op,
    binary: Entity<BinaryCard>,
}

impl OllamaTab {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let endpoint = providers(ctx, cx).ollama.endpoint;
        let url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(DEFAULT_OLLAMA_ENDPOINT)
                .default_value(endpoint.clone().unwrap_or_default())
        });
        cx.subscribe(&url, |this, _, e: &InputEvent, cx| match e {
            InputEvent::PressEnter { .. } => this.save_endpoint(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })
        .detach();
        let status = query(ctx, &[], |c| async move { c.ollama_status().await }, cx);
        cx.observe(&status, |_, _, cx| cx.notify()).detach();
        cx.observe_in(&ctx.settings, window, |this, _, window, cx| {
            let ollama = providers(&this.ctx, cx).ollama;
            if ollama.endpoint != this.endpoint {
                let shown = this.url.read(cx).value().to_string();
                let draft = shown.trim() != this.endpoint.as_deref().unwrap_or_default();
                this.endpoint = ollama.endpoint.clone();
                if !draft {
                    let text = ollama.endpoint.unwrap_or_default();
                    this.url.update(cx, |i, cx| i.set_value(text, window, cx));
                }
                this.status.update(cx, |q, cx| q.invalidate(cx));
            }
            this.settle_wanted(cx);
            cx.notify();
        })
        .detach();
        Self {
            ctx: ctx.clone(),
            status,
            endpoint,
            url,
            set_endpoint: Op::default(),
            wanted: None,
            sent: None,
            models: Op::default(),
            set_default: Op::default(),
            binary: cx.new(|cx| BinaryCard::new(ctx, BinaryKind::Ollama, window, cx)),
        }
    }

    fn selected(&self, cx: &App) -> Vec<String> {
        self.wanted
            .clone()
            .unwrap_or_else(|| providers(&self.ctx, cx).ollama.selected_models)
    }

    /// An unchanged URL re-probes instead of writing.
    fn save_endpoint(&mut self, cx: &mut Context<Self>) {
        let text = self.url.read(cx).value().trim().to_string();
        let next = (!text.is_empty()).then_some(text);
        let stored = providers(&self.ctx, cx)
            .ollama
            .endpoint
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty());
        if next == stored {
            self.status.update(cx, |q, cx| q.invalidate(cx));
            return;
        }
        if !self.set_endpoint.start() {
            return;
        }
        store::write(
            &self.ctx.settings,
            move |c| async move { c.ollama_set_endpoint(next).await },
            |this: &mut Self, result, cx| {
                this.set_endpoint.land(result);
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn toggle(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        let next: Vec<String> = self
            .selected(cx)
            .into_iter()
            .filter(|m| m != id)
            .chain(on.then(|| id.to_string()))
            .collect();
        self.wanted = Some(next.clone());
        if !self.models.busy {
            self.send(next, cx);
        }
        cx.notify();
    }

    /// One write at a time; toggles made meanwhile go out as one when it lands.
    fn send(&mut self, next: Vec<String>, cx: &mut Context<Self>) {
        self.models.start();
        self.sent = Some(next.clone());
        store::write(
            &self.ctx.settings,
            move |c| async move { c.ollama_set_selected_models(next).await },
            |this: &mut Self, result, cx| {
                if this.models.land(result).is_some() {
                    refresh_settings(&this.ctx, cx);
                    match this.wanted.clone() {
                        Some(w) if Some(&w) != this.sent.as_ref() => this.send(w, cx),
                        _ => this.settle_wanted(cx),
                    }
                } else {
                    this.wanted = None;
                    this.sent = None;
                }
                cx.notify();
            },
            cx,
        );
    }

    fn settle_wanted(&mut self, cx: &App) {
        let stored = providers(&self.ctx, cx).ollama.selected_models;
        if !self.models.busy && self.wanted.as_ref().is_some_and(|w| same_set(w, &stored)) {
            self.wanted = None;
            self.sent = None;
        }
    }

    fn set_default_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        if !self.set_default.start() {
            return;
        }
        store::write(
            &self.ctx.settings,
            move |c| async move { c.ollama_set_default_model(model).await },
            |this: &mut Self, result, cx| {
                this.set_default.land(result);
                refresh_settings(&this.ctx, cx);
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn server_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let q = self.status.read(cx);
        let fetching = !q.settled();
        let status = q.last().cloned();
        let reachable = status.as_ref().is_some_and(|s| s.reachable);
        let badge = match (fetching, status.filter(|s| s.reachable)) {
            (true, _) => badge("Checking…", Tone::Dim, cx),
            (false, Some(s)) => badge(
                format!("Connected · {} models", s.models.len()),
                Tone::Ok,
                cx,
            ),
            (false, None) => badge("Not reachable", Tone::Warn, cx),
        };
        let local = installed(binary(&self.ctx, BinaryKind::Ollama, cx).as_ref());
        ui::card(cx)
            .child(ui::card_title("Server", cx).mb(zpx(12.0)))
            .child(
                ui::copy("Server URL", cx)
                    .mb(zpx(4.0))
                    .font_weight(gpui::FontWeight::MEDIUM),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(tracked(
                        format!("{ID}:url"),
                        div().relative().flex_1().child(ui::input(&self.url, window, cx)),
                    ))
                    .child(primary(
                        format!("{ID}:url:save"),
                        if self.set_endpoint.busy { "Saving…" } else { "Save" },
                        self.set_endpoint.busy,
                        on(&this, |t, _, cx| t.save_endpoint(cx)),
                        cx,
                    )),
            )
            .child(
                ui::copy(
                    format!("Default {DEFAULT_OLLAMA_ENDPOINT}. Point at any reachable host (e.g. http://buildbox:11434)."),
                    cx,
                )
                .mt(zpx(4.0)),
            )
            .child(
                div()
                    .mt(zpx(12.0))
                    .flex()
                    .items_center()
                    .gap(zpx(12.0))
                    .child(badge)
                    .when(local, |el| {
                        el.child(hyprlayer_ui::badge::badge(
                            "Ollama CLI detected locally",
                            Tone::Dim,
                            cx,
                        ))
                    })
                    .child(div().flex_1())
                    .child(link(
                        format!("{ID}:refresh"),
                        "Refresh",
                        Some(Key::Retry),
                        false,
                        on(&this, |t, _, cx| t.status.update(cx, |q, cx| q.invalidate(cx))),
                        cx,
                    )),
            )
            .when(!reachable && !fetching, |el| {
                el.child(
                    ui::copy(
                        "Can't reach Ollama. Make sure it's running (ollama serve).",
                        cx,
                    )
                    .mt(zpx(8.0)),
                )
            })
            .children(error_note(q.error(), cx))
    }

    fn models_card(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let ollama = providers(&self.ctx, cx).ollama;
        let selected = self.selected(cx);
        let installed_models = self
            .status
            .read(cx)
            .last()
            .map(|s| s.models.clone())
            .unwrap_or_default();
        let card = ui::card(cx).child(
            counted_title("Models", format!("{} selected", selected.len()), cx).mb(zpx(12.0)),
        );
        if installed_models.is_empty() {
            return card.child(ui::copy(
                "No models installed on this server. Pull one first, e.g. ollama pull qwen2.5-coder, then Refresh.",
                cx,
            ));
        }
        let rows = installed_models.iter().map(|m| {
            let on_now = selected.contains(&m.id);
            let detail = [m.parameter_size.clone(), m.family.clone()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
            let id = m.id.clone();
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(zpx(12.0))
                .px(zpx(12.0))
                .py(zpx(8.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink)
                                .child(m.id.clone()),
                        )
                        .when(!detail.is_empty(), |el| {
                            el.child(div().typed(Type::Ui).text_color(t.ink_dim).child(detail))
                        }),
                )
                .child(ui::switch(
                    format!("{ID}:model:{}", m.id),
                    on_now,
                    false,
                    on(&this, move |t, _, cx| t.toggle(&id, !on_now, cx)),
                    cx,
                ))
        });
        let default = ollama.default_model.clone();
        card.child(
            ui::card_desc("Choose which installed models appear in the composer.", cx)
                .mb(zpx(12.0)),
        )
        .child(div().flex().flex_col().gap(zpx(6.0)).children(rows))
        .when(!selected.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .mt(zpx(16.0))
                    .border_t_1()
                    .border_color(t.edge.opacity(0.5))
                    .child(ui::row(
                        "Default model",
                        None,
                        ui::select(
                            format!("{ID}:default-model"),
                            ollama.default_model.as_deref().unwrap_or(""),
                            choices(&selected),
                            self.set_default.busy,
                            &self.ctx.menus,
                            on_pick(&this, move |t, v, _, cx| {
                                let v = (!v.is_empty()).then(|| v.to_string());
                                if v != default {
                                    t.set_default_model(v, cx);
                                }
                            }),
                            cx,
                        )
                        .w(zpx(224.0)),
                        cx,
                    )),
            )
        })
    }

    fn commit_card(&self, cx: &App) -> Div {
        let ollama = providers(&self.ctx, cx).ollama;
        let ctx = self.ctx.clone();
        commit_ship(
            &self.ctx,
            HarnessTab::Ollama,
            "Model",
            || {
                ui::select(
                    format!("{ID}:commit-model"),
                    ollama.commit_model.as_deref().unwrap_or(""),
                    choices(&self.selected(cx)),
                    false,
                    &self.ctx.menus,
                    ui::pick(move |v, _, cx| {
                        let v = (!v.is_empty()).then(|| v.to_string());
                        patch(&ctx, cx, move |p| p.ollama.commit_model = v.clone());
                    }),
                    cx,
                )
                .w(zpx(224.0))
                .into_any_element()
            },
            cx,
        )
    }

    pub fn dump(&self, cx: &App) -> Value {
        let ollama = providers(&self.ctx, cx).ollama;
        let store = self.ctx.settings.read(cx);
        let q = self.status.read(cx);
        json!({
            "status": query_dump(q, json!(q.last().map(|s| json!({
                "reachable": s.reachable,
                "endpoint": s.endpoint,
                "models": s.models.iter().map(|m| &m.id).collect::<Vec<_>>(),
            })))),
            "endpoint": ollama.endpoint,
            "url": self.url.read(cx).value().to_string(),
            "setEndpoint": self.set_endpoint.dump(),
            "selectedModels": ollama.selected_models,
            "wanted": self.wanted,
            "models": self.models.dump(),
            "defaultModel": ollama.default_model,
            "commitModel": ollama.commit_model,
            "commitShip": commit_ship_dump(&self.ctx, HarnessTab::Ollama, cx),
            "setDefault": self.set_default.dump(),
            "opencodeInstalled": installed(binary(&self.ctx, BinaryKind::OpenCode, cx).as_ref()),
            "binary": self.binary.read(cx).dump(cx),
            "localBinary": installed(binary(&self.ctx, BinaryKind::Ollama, cx).as_ref()),
            "pending": store.pending(),
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}

impl Render for OllamaTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reachable = self.status.read(cx).last().is_some_and(|s| s.reachable);
        let opencode = installed(binary(&self.ctx, BinaryKind::OpenCode, cx).as_ref());
        let local = binary(&self.ctx, BinaryKind::Ollama, cx).is_some();
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .children(error_note(self.ctx.settings.read(cx).error.as_ref(), cx))
            .children(error_note(self.set_endpoint.error.as_ref(), cx))
            .children(error_note(self.models.error.as_ref(), cx))
            .children(error_note(self.set_default.error.as_ref(), cx))
            .child(intro(
                "ol",
                "Ollama",
                "Run local or self-hosted models through the OpenCode harness",
                format!("{ID}:docs"),
                DOCS_URL,
                cx,
            ))
            .when(!opencode, |el| {
                el.child(
                    ui::card(cx)
                        .child(
                            div()
                                .flex()
                                .child(badge("OpenCode required", Tone::Warn, cx)),
                        )
                        .child(
                            ui::copy(
                                "Ollama models require OpenCode. Install it from the OpenCode tab.",
                                cx,
                            )
                            .mt(zpx(8.0)),
                        ),
                )
            })
            .child(self.server_card(window, cx))
            .when(reachable, |el| el.child(self.models_card(cx)))
            .child(self.commit_card(cx))
            .when(local, |el| {
                el.child(
                    ui::card(cx)
                        .child(ui::card_title("Local install (optional)", cx).mb(zpx(12.0)))
                        .child(
                            ui::card_desc("Only needed when Ollama runs on this machine.", cx)
                                .mb(zpx(8.0)),
                        )
                        .child(self.binary.clone()),
                )
            })
    }
}

/// "No default", then the selected models under the `ollama/` prefix OpenCode routes them by.
fn choices(selected: &[String]) -> Vec<Choice> {
    std::iter::once(Choice::new("", "No default"))
        .chain(
            selected
                .iter()
                .map(|id| Choice::new(format!("ollama/{id}"), id.clone())),
        )
        .collect()
}

fn same_set(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && b.iter().all(|id| a.contains(id))
}
