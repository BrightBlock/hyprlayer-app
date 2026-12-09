//! Codex (`CodexHarnessTab.tsx`): sign-in through Codex itself (`codex_probe`, login with a key,
//! logout), the models the composer offers and their defaults (`providers.codex`).

use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_core::codex::{CodexModel, CodexProbe};
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::settings::CodexSettings;
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::super::binaries::BinaryCard;
use super::super::store;
use super::super::ui::{self, Choice, Pick};
use super::super::Ctx;
use super::super::HarnessTab;
use super::models::codex_efforts;
use super::models_dialog::{self, Group, OnSave, Picker, Row, Spec};
use super::{
    auth_card, auth_section, binary, binary_card, call_in, commit_ship, commit_ship_dump,
    counted_title, detail_rows, disclosure, error_note, install_badge, installed, intro, item_row,
    link, loading, login, login_button, on, patch, primary, providers, query, query_dump, reauth,
    refresh_settings, reveal_binary, spinning, Op,
};
use crate::catalog::{codex_stale, unique};
use crate::query::Query;

const DOCS_URL: &str = "https://developers.openai.com/codex";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    ChatGpt,
    ApiKey,
}

pub struct CodexTab {
    ctx: Ctx,
    /// Built once Codex is installed: it spawns `codex app-server`.
    probe: Option<Entity<Query<(), CodexProbe>>>,
    /// A local choice that follows the signed-in method when it changes.
    mode: Mode,
    seen_method: Option<String>,
    key: Entity<InputState>,
    login: Op,
    logout: Op,
    redetect: Op,
    advanced: Option<bool>,
    /// The last "Open in Finder" failure, for the state dump.
    reveal_failed: Option<String>,
    binary: Entity<BinaryCard>,
    picker: Option<WeakEntity<Picker>>,
}

impl CodexTab {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let key = cx.new(|cx| InputState::new(window, cx).placeholder("sk-…").masked(true));
        cx.subscribe_in(
            &key,
            window,
            |this, _, e: &InputEvent, window, cx| match e {
                InputEvent::PressEnter { .. } => this.sign_in(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        )
        .detach();
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        Self {
            ctx: ctx.clone(),
            probe: None,
            mode: Mode::ChatGpt,
            seen_method: None,
            key,
            login: Op::default(),
            logout: Op::default(),
            redetect: Op::default(),
            advanced: None,
            reveal_failed: None,
            binary: cx.new(|cx| BinaryCard::new(ctx, BinaryKind::Codex, window, cx)),
            picker: None,
        }
    }

    fn installed(&self, cx: &App) -> bool {
        installed(binary(&self.ctx, BinaryKind::Codex, cx).as_ref())
    }

    fn probe(&mut self, cx: &mut Context<Self>) -> Option<Entity<Query<(), CodexProbe>>> {
        if self.probe.is_none() && self.installed(cx) {
            let q = query(&self.ctx, &[], |c| async move { c.codex_probe().await }, cx);
            q.update(cx, |q, cx| q.reread_on_focus(codex_stale, cx));
            cx.observe(&q, |this, q, cx| {
                let method = q.read(cx).last().and_then(|p| p.auth.method.clone());
                if method != this.seen_method {
                    this.mode = match method.as_deref() {
                        Some("apiKey") => Mode::ApiKey,
                        Some(_) => Mode::ChatGpt,
                        None => this.mode,
                    };
                    this.seen_method = method;
                }
                cx.notify();
            })
            .detach();
            self.probe = Some(q);
        }
        self.probe.clone()
    }

    fn reprobe(&self, cx: &mut App) {
        if let Some(q) = &self.probe {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    fn models(&self, cx: &App) -> Vec<CodexModel> {
        self.probe
            .as_ref()
            .and_then(|q| q.read(cx).last().map(|p| p.models.clone()))
            .unwrap_or_default()
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.key.read(cx).value().trim().to_string();
        if key.is_empty() || !self.login.start() {
            return;
        }
        call_in(
            &self.ctx,
            move |c| async move { c.codex_login_with_api_key(key).await },
            |this: &mut Self, result, window, cx| {
                // The draft clears only once Codex took it.
                if this.login.land(result).is_some() {
                    this.key.update(cx, |i, cx| i.set_value("", window, cx));
                    this.reprobe(cx);
                    reauth::succeeded(&this.ctx, HarnessTab::Codex, cx);
                }
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn run_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (ctx, this) = (self.ctx.clone(), cx.weak_entity());
        let spec = login::Spec {
            title: "Sign in to Codex",
            command: "codex login",
            tail: "in a terminal; it opens a browser to finish signing in.",
        };
        let signed_in = move |cx: &mut App| {
            let _ = this.update(cx, |t, cx| t.reprobe(cx));
            reauth::succeeded(&ctx, HarnessTab::Codex, cx);
        };
        login::open(&self.ctx, spec, signed_in, window, cx);
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        if !self.logout.start() {
            return;
        }
        store::call(
            &self.ctx.connection,
            &self.ctx.io,
            |c| async move { c.codex_logout().await },
            |this: &mut Self, result, cx| {
                if this.logout.land(result).is_some() {
                    this.reprobe(cx);
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn redetect(&mut self, cx: &mut Context<Self>) {
        if !self.redetect.start() {
            return;
        }
        store::call(
            &self.ctx.connection,
            &self.ctx.io,
            |c| async move { c.redetect_binaries().await },
            |this: &mut Self, result, cx| {
                this.redetect.land(result);
                refresh_settings(&this.ctx, cx);
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let available = self.models(cx);
        let codex = providers(&self.ctx, cx).codex;
        let spec = Spec {
            id: "settings:harness:codex:picker".into(),
            search: "Filter Codex models",
            empty: "Codex returned no models. Sign in with `codex login`, then refresh.",
            groups: vec![Group {
                key: "codex".into(),
                label: None,
                models: available
                    .iter()
                    .map(|m| Row {
                        id: m.id.clone(),
                        name: m.display_name.clone(),
                        detail: None,
                    })
                    .collect(),
            }],
            selected: effective(&codex, &available),
            custom: None,
            all: None,
        };
        let ctx = self.ctx.clone();
        let on_save: OnSave = Rc::new(move |next, _, cx| set_selected(&ctx, next, &available, cx));
        self.picker = Some(models_dialog::open(spec, on_save, window, cx));
    }

    fn status_row(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let probe = self.probe.as_ref().map(|q| q.read(cx));
        let checking = probe.is_some_and(|q| !q.settled());
        let signed_in = probe
            .and_then(|q| q.last())
            .is_some_and(|p| p.auth.signed_in());
        let badge = match (checking, signed_in) {
            (true, _) => spinning("Checking…", cx),
            (false, true) => ui::badge("Connected", ui::Tone::Ok, cx),
            (false, false) => ui::badge("Not signed in", ui::Tone::Warn, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(badge)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(12.0))
                            .when(signed_in && !checking, |el| {
                                el.child(link(
                                    "settings:harness:codex:sign-out",
                                    if self.logout.busy {
                                        "Signing out…"
                                    } else {
                                        "Sign out"
                                    },
                                    None,
                                    self.logout.busy,
                                    on(&this, |t, _, cx| t.sign_out(cx)),
                                    cx,
                                ))
                            })
                            .child(link(
                                "settings:harness:codex:refresh",
                                "Refresh",
                                Some(Key::Retry),
                                false,
                                on(&this, |t, _, cx| t.reprobe(cx)),
                                cx,
                            )),
                    ),
            )
            .children(error_note(self.logout.error.as_ref(), cx))
            .children(error_note(probe.and_then(|q| q.error()), cx))
    }

    fn auth_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let auth = self
            .probe
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .map(|p| p.auth.clone())
            .unwrap_or_default();
        let panel = match self.mode {
            Mode::ChatGpt => div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(self.status_row(cx))
                .when(auth.signed_in(), |el| {
                    el.child(detail_rows(
                        &[
                            ("Method", auth.method.as_deref().map(method_label)),
                            ("Account", auth.email.clone()),
                            ("Plan", auth.plan.clone()),
                        ],
                        cx,
                    ))
                })
                .child(login_button(
                    "settings:harness:codex:login",
                    "Run codex login",
                    on(&this, |t, window, cx| t.run_login(window, cx)),
                    cx,
                )),
            Mode::ApiKey => {
                let blank = self.key.read(cx).value().trim().is_empty();
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(self.status_row(cx))
                    .child(ui::copy("OpenAI API key", cx))
                    .child(
                        div()
                            .flex()
                            .gap(zpx(8.0))
                            .child(tracked(
                                "settings:harness:codex:api-key",
                                div()
                                    .relative()
                                    .w(zpx(360.0))
                                    .child(ui::input(&self.key, window, cx)),
                            ))
                            .child(primary(
                                "settings:harness:codex:api-key:sign-in",
                                if self.login.busy {
                                    "Signing in…"
                                } else {
                                    "Sign in"
                                },
                                blank || self.login.busy,
                                on(&this, |t, window, cx| t.sign_in(window, cx)),
                                cx,
                            )),
                    )
                    .child(ui::copy(
                        "Codex keeps the key; Hyprlayer doesn't store a copy.",
                        cx,
                    ))
                    .children(error_note(self.login.error.as_ref(), cx))
            }
        };
        let pick = |mode: Mode| {
            on(&this, move |t, _, cx| {
                t.mode = mode;
                cx.notify();
            })
        };
        auth_section(
            [
                auth_card(
                    "settings:harness:codex:auth:chatgpt",
                    "ChatGPT",
                    "Sign in with your ChatGPT plan",
                    self.mode == Mode::ChatGpt,
                    pick(Mode::ChatGpt),
                    cx,
                ),
                auth_card(
                    "settings:harness:codex:auth:api-key",
                    "API key",
                    "Use an OpenAI API key (enterprise)",
                    self.mode == Mode::ApiKey,
                    pick(Mode::ApiKey),
                    cx,
                ),
            ],
            panel,
            cx,
        )
    }

    /// The composer's model choices (the effective selection) and the efforts they offer.
    fn choices(&self, cx: &App) -> (Vec<Choice>, Vec<Choice>) {
        let codex = providers(&self.ctx, cx).codex;
        let available = self.models(cx);
        let ids = effective(&codex, &available);
        let offered = unique(
            available
                .iter()
                .filter(|m| ids.contains(&m.id))
                .flat_map(|m| m.supported_efforts.iter().cloned()),
        );
        let models = ids
            .iter()
            .map(|id| {
                let name = available
                    .iter()
                    .find(|m| &m.id == id)
                    .map_or_else(|| id.clone(), |m| m.display_name.clone());
                Choice::new(id.clone(), name)
            })
            .collect();
        (models, codex_efforts(&offered))
    }

    /// A select whose `""` is "Codex default".
    fn select(
        &self,
        id: &str,
        value: &Option<String>,
        choices: &[Choice],
        field: Field,
        width: f32,
        cx: &App,
    ) -> gpui::Stateful<Div> {
        let all = std::iter::once(Choice::new("", "Codex default"))
            .chain(choices.iter().cloned())
            .collect();
        ui::select(
            format!("settings:harness:codex:{id}"),
            value.as_deref().unwrap_or(""),
            all,
            false,
            &self.ctx.menus,
            set(&self.ctx, field),
            cx,
        )
        .w(zpx(width))
    }

    /// Shown once Codex has listed its models, as the defaults draw from them.
    fn defaults_card(&self, cx: &App) -> Div {
        let codex = providers(&self.ctx, cx).codex;
        let (models, efforts) = self.choices(cx);
        ui::card(cx)
            .child(ui::card_head(
                "Defaults for new chats",
                Some("Change per tab in the composer."),
                cx,
            ))
            .child(ui::rows(
                [
                    ui::row(
                        "Default model",
                        None,
                        self.select(
                            "default-model",
                            &codex.default_model,
                            &models,
                            |c, v| c.default_model = v,
                            224.0,
                            cx,
                        ),
                        cx,
                    ),
                    ui::row(
                        "Default effort",
                        Some("Higher is slower and uses more of your plan."),
                        self.select(
                            "default-effort",
                            &codex.default_effort,
                            &efforts,
                            |c, v| c.default_effort = v,
                            224.0,
                            cx,
                        ),
                        cx,
                    ),
                ]
                .map(IntoElement::into_any_element),
                cx,
            ))
    }

    fn commit_card(&self, cx: &App) -> Div {
        let codex = providers(&self.ctx, cx).codex;
        commit_ship(
            &self.ctx,
            HarnessTab::Codex,
            "Model and effort",
            || {
                let (models, efforts) = self.choices(cx);
                div()
                    .flex()
                    .gap(zpx(8.0))
                    .child(self.select(
                        "commit-model",
                        &codex.commit_model,
                        &models,
                        |c, v| c.commit_model = v,
                        160.0,
                        cx,
                    ))
                    .child(self.select(
                        "commit-effort",
                        &codex.commit_effort,
                        &efforts,
                        |c, v| c.commit_effort = v,
                        128.0,
                        cx,
                    ))
                    .into_any_element()
            },
            cx,
        )
    }

    fn models_card(&self, installed: bool, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let codex = providers(&self.ctx, cx).codex;
        let available = self.models(cx);
        let probe = self.probe.as_ref().map(|q| q.read(cx));
        let is_loading = probe.is_some_and(loading);
        let probe_error = probe.and_then(|q| q.error()).cloned();
        let ids = effective(&codex, &available);
        let using_all = codex.selected_models.is_empty() && !available.is_empty();
        let ctx = self.ctx.clone();
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(counted_title(
                "Models",
                format!("{} selected", ids.len()),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .when(!codex.selected_models.is_empty(), |el| {
                        el.child(link(
                            "settings:harness:codex:models:reset",
                            "Reset to default",
                            None,
                            false,
                            ui::click(move |_, cx| {
                                patch(&ctx, cx, |p| p.codex.selected_models = Vec::new())
                            }),
                            cx,
                        ))
                    })
                    .child(ui::icon_label_button(
                        "settings:harness:codex:models:add",
                        Some(Key::Add),
                        "Add models",
                        !installed || is_loading,
                        on(&this, |t, window, cx| t.open_picker(window, cx)),
                        cx,
                    )),
            );
        let card = ui::card(cx).gap(zpx(12.0)).child(header);
        if !installed {
            return card.child(ui::copy("Install Codex to choose models.", cx));
        }
        if is_loading {
            return card.child(spinning("Loading models from Codex…", cx));
        }
        if let Some(e) = probe_error.filter(|_| available.is_empty()) {
            return card.child(ui::note(e.message, true, cx));
        }
        if available.is_empty() {
            return card.child(ui::copy(
                "Codex didn't return any models. Sign in with codex login, then refresh.",
                cx,
            ));
        }
        let name = |id: &str| {
            available
                .iter()
                .find(|m| m.id == id)
                .map_or_else(|| id.to_string(), |m| m.display_name.clone())
        };
        let rows = ids.iter().map(|id| {
            let next: Vec<String> = ids.iter().filter(|m| *m != id).cloned().collect();
            let (ctx, available) = (self.ctx.clone(), available.clone());
            item_row(
                format!("settings:harness:codex:models:remove:{id}"),
                name(id),
                Some(id.clone()),
                Vec::new(),
                ui::click(move |_, cx| set_selected(&ctx, next.clone(), &available, cx)),
                cx,
            )
        });
        card.when(using_all, |el| {
            el.child(ui::copy(
                "Every Codex model shows in the composer until you remove one.",
                cx,
            ))
        })
        .child(div().flex().flex_col().gap(zpx(6.0)).children(rows))
    }

    fn advanced_card(&self, installed: bool, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let open = self.advanced.unwrap_or(!installed);
        let status = binary(&self.ctx, BinaryKind::Codex, cx);
        ui::card(cx)
            .gap(zpx(12.0))
            .child(disclosure(
                "settings:harness:codex:advanced",
                if installed {
                    "Advanced"
                } else {
                    "Install Codex"
                },
                open,
                on(&this, move |t, _, cx| {
                    t.advanced = Some(!open);
                    cx.notify();
                }),
                cx,
            ))
            .when(open, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .child(install_badge(status.as_ref(), cx))
                        .children(reveal_binary(
                            "settings:harness:codex:advanced:reveal",
                            status.as_ref(),
                            &this,
                            |t: &mut Self| &mut t.reveal_failed,
                            cx,
                        ))
                        .child(div().flex_1())
                        .child(link(
                            "settings:harness:codex:redetect",
                            if self.redetect.busy {
                                "Refreshing…"
                            } else {
                                "Refresh"
                            },
                            Some(Key::Retry),
                            self.redetect.busy,
                            on(&this, |t, _, cx| t.redetect(cx)),
                            cx,
                        )),
                )
                .when(!installed, |el| el.child(install_hint(cx)))
                .children(error_note(self.redetect.error.as_ref(), cx))
                .child(
                    div()
                        .child(
                            ui::copy("Override the auto-detected Codex executable.", cx)
                                .mb(zpx(8.0)),
                        )
                        .child(binary_card(
                            &self.binary,
                            &self.ctx,
                            BinaryKind::Codex,
                            "Codex status unavailable.",
                            cx,
                        )),
                )
            })
    }

    pub fn dump(&self, cx: &App) -> Value {
        let codex = providers(&self.ctx, cx).codex;
        let available = self.models(cx);
        let store = self.ctx.settings.read(cx);
        let installed = self.installed(cx);
        json!({
            "installed": installed,
            "probe": self.probe.as_ref().map(|q| {
                let q = q.read(cx);
                query_dump(q, json!(q.last().map(|p| json!({
                    "auth": p.auth,
                    "models": p.models.iter().map(|m| &m.id).collect::<Vec<_>>(),
                }))))
            }),
            "authMode": match self.mode { Mode::ChatGpt => "chatgpt", Mode::ApiKey => "apiKey" },
            "apiKey": { "draft": !self.key.read(cx).value().is_empty() },
            "login": self.login.dump(),
            "logout": self.logout.dump(),
            "redetect": self.redetect.dump(),
            "selectedModels": codex.selected_models,
            "effective": effective(&codex, &available),
            "defaultModel": codex.default_model,
            "defaultEffort": codex.default_effort,
            "commitModel": codex.commit_model,
            "commitEffort": codex.commit_effort,
            "commitShip": commit_ship_dump(&self.ctx, HarnessTab::Codex, cx),
            "advanced": self.advanced.unwrap_or(!installed),
            "revealFailed": self.reveal_failed,
            "binary": self.binary.read(cx).dump(cx),
            "picker": self.picker.as_ref().and_then(|p| p.upgrade()).map(|p| p.read(cx).dump(cx)),
            "pending": store.pending(),
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}

/// "Install Codex to use it here.", then the install command as code.
fn install_hint(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(zpx(6.0))
        .child(ui::copy("Install Codex to use it here.", cx))
        .child(
            div()
                .typed(Type::Meta)
                .text_color(t.ink_2)
                .child("npm i -g @openai/codex"),
        )
}

impl Render for CodexTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let installed = self.installed(cx);
        self.probe(cx);
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .children(error_note(self.ctx.settings.read(cx).error.as_ref(), cx))
            .child(intro(
                "cx",
                "Codex",
                "OpenAI's coding agent",
                "settings:harness:codex:docs",
                DOCS_URL,
                cx,
            ))
            .when(!installed, |el| el.child(self.advanced_card(false, cx)))
            .when(installed, |el| el.child(self.auth_card(window, cx)))
            .when(installed && !self.models(cx).is_empty(), |el| {
                el.child(self.defaults_card(cx))
            })
            .child(self.commit_card(cx))
            .child(self.models_card(installed, cx))
            .when(installed, |el| el.child(self.advanced_card(true, cx)))
    }
}

type Field = fn(&mut CodexSettings, Option<String>);

/// The chosen models, or every model Codex offers while none are chosen.
fn effective(codex: &CodexSettings, available: &[CodexModel]) -> Vec<String> {
    if codex.selected_models.is_empty() {
        available.iter().map(|m| m.id.clone()).collect()
    } else {
        codex.selected_models.clone()
    }
}

/// Drops a default or effort the new selection no longer offers.
fn set_selected(ctx: &Ctx, next: Vec<String>, available: &[CodexModel], cx: &mut App) {
    let offered: HashSet<String> = available
        .iter()
        .filter(|m| next.contains(&m.id))
        .flat_map(|m| m.supported_efforts.iter().cloned())
        .collect();
    patch(ctx, cx, move |p| {
        let c = &mut p.codex;
        let selected = |m: &String| next.contains(m);
        let effort = |e: &String| offered.is_empty() || offered.contains(e);
        c.selected_models = next.clone();
        c.default_model = c.default_model.take().filter(selected);
        c.commit_model = c.commit_model.take().filter(selected);
        c.default_effort = c.default_effort.take().filter(effort);
        c.commit_effort = c.commit_effort.take().filter(effort);
    });
}

/// `""` is "Codex default".
fn set(ctx: &Ctx, field: Field) -> Pick {
    let ctx = ctx.clone();
    ui::pick(move |v, _, cx| {
        let v = (!v.is_empty()).then(|| v.to_string());
        patch(&ctx, cx, move |p| field(&mut p.codex, v.clone()));
    })
}

fn method_label(method: &str) -> String {
    match method {
        "chatgpt" => "ChatGPT",
        "apiKey" => "API key",
        "amazonBedrock" => "Amazon Bedrock",
        other => other,
    }
    .to_string()
}
