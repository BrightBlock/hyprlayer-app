use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, WeakEntity, Window, div,
};
use hyprlayer_core::antigravity::{AntigravityModel, AntigravityProbe};
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::settings::AntigravitySettings;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use serde_json::{Value, json};

use super::super::Ctx;
use super::super::HarnessTab;
use super::super::binaries::BinaryCard;
use super::super::ui::{self, Choice, Pick};
use super::models::antigravity_efforts;
use super::models_dialog::{self, Group, OnSave, Picker, Row, Spec};
use super::{
    Op, binary, binary_card, commit_ship, commit_ship_dump, counted_title, detail_rows, disclosure,
    error_note, install_badge, installed, intro, item_row, link, loading, login, login_button, on,
    patch, providers, query_dump, reauth, refresh_settings, reveal_binary, spinning,
};
use crate::catalog::unique;
use crate::query::Query;

const DOCS_URL: &str = "https://antigravity.google/docs";
const CHECKING: &str = "Checking…";
const CONNECTED: &str = "Connected";
const SIGNED_OUT: &str = "Not signed in";
const UNCHECKED: &str = "Couldn't check";

pub struct AntigravityTab {
    ctx: Ctx,
    probe: Option<Entity<Query<(), AntigravityProbe>>>,
    redetect: Op,
    advanced: Option<bool>,
    reveal_failed: Option<String>,
    binary: Entity<BinaryCard>,
    picker: Option<WeakEntity<Picker>>,
}

impl AntigravityTab {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        Self {
            ctx: ctx.clone(),
            probe: None,
            redetect: Op::default(),
            advanced: None,
            reveal_failed: None,
            binary: cx.new(|cx| BinaryCard::new(ctx, BinaryKind::Antigravity, window, cx)),
            picker: None,
        }
    }

    fn installed(&self, cx: &App) -> bool {
        installed(binary(&self.ctx, BinaryKind::Antigravity, cx).as_ref())
    }

    fn probe(&mut self, cx: &mut Context<Self>) -> Option<Entity<Query<(), AntigravityProbe>>> {
        if self.probe.is_none()
            && self.installed(cx)
            && self.ctx.connection.read(cx).antigravity_supported()
        {
            let q = crate::catalog::antigravity_probe(&self.ctx.connection, &self.ctx.io, cx);
            cx.observe(&q, |_, _, cx| cx.notify()).detach();
            self.probe = Some(q);
        }
        self.probe.clone()
    }

    fn reprobe(&self, cx: &mut App) {
        if let Some(q) = &self.probe {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    fn models(&self, cx: &App) -> Vec<AntigravityModel> {
        self.probe
            .as_ref()
            .and_then(|q| q.read(cx).last().map(|p| p.models.clone()))
            .unwrap_or_default()
    }

    fn run_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (ctx, this) = (self.ctx.clone(), cx.weak_entity());
        let spec = login::Spec {
            title: "Sign in to Antigravity",
            command: "agy login",
            tail: "in a terminal; it opens a browser to finish signing in.",
        };
        let signed_in = move |cx: &mut App| {
            let _ = this.update(cx, |t, cx| t.reprobe(cx));
            reauth::succeeded(&ctx, HarnessTab::Antigravity, cx);
        };
        login::open(&self.ctx, spec, signed_in, window, cx);
    }

    fn redetect(&mut self, cx: &mut Context<Self>) {
        if !self.redetect.start() {
            return;
        }
        crate::services::call_on(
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
        let antigravity = providers(&self.ctx, cx).antigravity;
        let spec = Spec {
            id: "settings:harness:antigravity:picker".into(),
            search: "Filter Antigravity models",
            empty: "Antigravity returned no models. Sign in with `agy login`, then refresh.",
            groups: vec![Group {
                key: "antigravity".into(),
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
            selected: effective(&antigravity, &available),
            custom: None,
            all: None,
        };
        let ctx = self.ctx.clone();
        let on_save: OnSave = Rc::new(move |next, _, cx| set_selected(&ctx, next, &available, cx));
        self.picker = Some(models_dialog::open(spec, on_save, window, cx));
    }

    fn status(&self, cx: &App) -> &'static str {
        let probe = self.probe.as_ref().map(|q| q.read(cx));
        let signed_in = probe.and_then(|q| q.last()).map(|p| p.signed_in);
        match signed_in {
            _ if probe.is_some_and(|q| !q.settled()) => CHECKING,
            Some(true) => CONNECTED,
            _ if probe.is_some_and(|q| q.error().is_some()) => UNCHECKED,
            Some(false) | None => SIGNED_OUT,
        }
    }

    fn status_row(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let probe = self.probe.as_ref().map(|q| q.read(cx));
        let badge = match self.status(cx) {
            CHECKING => spinning(CHECKING, cx),
            CONNECTED => badge(CONNECTED, Tone::Ok, cx),
            other => badge(other, Tone::Warn, cx),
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
                    .child(link(
                        "settings:harness:antigravity:refresh",
                        "Refresh",
                        Some(Key::Retry),
                        false,
                        on(&this, |t, _, cx| t.reprobe(cx)),
                        cx,
                    )),
            )
            .children(error_note(probe.and_then(|q| q.error()), cx))
    }

    fn auth_card(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let signed_in = self
            .probe
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .filter(|p| p.signed_in)
            .cloned();
        ui::card(cx)
            .gap(zpx(12.0))
            .child(ui::card_title("Authentication", cx))
            .child(self.status_row(cx))
            .when_some(signed_in, |el, p| {
                el.child(detail_rows(
                    &[("Method", p.method), ("Account", p.account)],
                    cx,
                ))
            })
            .child(login_button(
                "settings:harness:antigravity:login",
                "Run agy login",
                on(&this, |t, window, cx| t.run_login(window, cx)),
                cx,
            ))
    }

    fn choices(&self, cx: &App) -> (Vec<Choice>, Vec<Choice>) {
        let antigravity = providers(&self.ctx, cx).antigravity;
        let available = self.models(cx);
        let ids = effective(&antigravity, &available);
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
        (models, antigravity_efforts(&offered))
    }

    fn select(
        &self,
        id: &str,
        value: &Option<String>,
        choices: &[Choice],
        field: Field,
        width: f32,
        cx: &App,
    ) -> gpui::Stateful<Div> {
        let all = std::iter::once(Choice::new("", "Antigravity default"))
            .chain(choices.iter().cloned())
            .collect();
        ui::select(
            format!("settings:harness:antigravity:{id}"),
            value.as_deref().unwrap_or(""),
            all,
            false,
            &self.ctx.menus,
            set(&self.ctx, field),
            cx,
        )
        .w(zpx(width))
    }

    fn defaults_card(&self, cx: &App) -> Div {
        let antigravity = providers(&self.ctx, cx).antigravity;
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
                            &antigravity.default_model,
                            &models,
                            |a, v| a.default_model = v,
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
                            &antigravity.default_effort,
                            &efforts,
                            |a, v| a.default_effort = v,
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
        let antigravity = providers(&self.ctx, cx).antigravity;
        commit_ship(
            &self.ctx,
            HarnessTab::Antigravity,
            "Model and effort",
            || {
                let (models, efforts) = self.choices(cx);
                div()
                    .flex()
                    .gap(zpx(8.0))
                    .child(self.select(
                        "commit-model",
                        &antigravity.commit_model,
                        &models,
                        |a, v| a.commit_model = v,
                        160.0,
                        cx,
                    ))
                    .child(self.select(
                        "commit-effort",
                        &antigravity.commit_effort,
                        &efforts,
                        |a, v| a.commit_effort = v,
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
        let antigravity = providers(&self.ctx, cx).antigravity;
        let available = self.models(cx);
        let probe = self.probe.as_ref().map(|q| q.read(cx));
        let is_loading = probe.is_some_and(loading);
        let probe_error = probe.and_then(|q| q.error()).cloned();
        let ids = effective(&antigravity, &available);
        let using_all = antigravity.selected_models.is_empty() && !available.is_empty();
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
                    .when(!antigravity.selected_models.is_empty(), |el| {
                        el.child(link(
                            "settings:harness:antigravity:models:reset",
                            "Reset to default",
                            None,
                            false,
                            ui::click(move |_, cx| {
                                patch(&ctx, cx, |p| p.antigravity.selected_models = Vec::new())
                            }),
                            cx,
                        ))
                    })
                    .child(ui::icon_label_button(
                        "settings:harness:antigravity:models:add",
                        Some(Key::Add),
                        "Add models",
                        !installed || is_loading,
                        on(&this, |t, window, cx| t.open_picker(window, cx)),
                        cx,
                    )),
            );
        let card = ui::card(cx).gap(zpx(12.0)).child(header);
        if !installed {
            return card.child(ui::copy("Install Antigravity to choose models.", cx));
        }
        if is_loading {
            return card.child(spinning("Loading models from Antigravity…", cx));
        }
        if let Some(e) = probe_error.filter(|_| available.is_empty()) {
            return card.child(ui::note(e.message, true, cx));
        }
        if available.is_empty() {
            return card.child(ui::copy(
                "Antigravity didn't return any models. Sign in with agy login, then refresh.",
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
                format!("settings:harness:antigravity:models:remove:{id}"),
                name(id),
                Some(id.clone()),
                Vec::new(),
                ui::click(move |_, cx| set_selected(&ctx, next.clone(), &available, cx)),
                cx,
            )
        });
        card.when(using_all, |el| {
            el.child(ui::copy(
                "Every Antigravity model shows in the composer until you remove one.",
                cx,
            ))
        })
        .child(div().flex().flex_col().gap(zpx(6.0)).children(rows))
    }

    fn advanced_card(&self, installed: bool, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let open = self.advanced.unwrap_or(!installed);
        let status = binary(&self.ctx, BinaryKind::Antigravity, cx);
        ui::card(cx)
            .gap(zpx(12.0))
            .child(disclosure(
                "settings:harness:antigravity:advanced",
                if installed {
                    "Advanced"
                } else {
                    "Install Antigravity"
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
                            "settings:harness:antigravity:advanced:reveal",
                            status.as_ref(),
                            &this,
                            |t: &mut Self| &mut t.reveal_failed,
                            cx,
                        ))
                        .child(div().flex_1())
                        .child(link(
                            "settings:harness:antigravity:redetect",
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
                .when(!installed, |el| {
                    el.child(ui::copy(
                        "Install the Antigravity CLI (agy) to use it here.",
                        cx,
                    ))
                })
                .children(error_note(self.redetect.error.as_ref(), cx))
                .child(
                    div()
                        .child(
                            ui::copy("Override the auto-detected Antigravity executable.", cx)
                                .mb(zpx(8.0)),
                        )
                        .child(binary_card(
                            &self.binary,
                            &self.ctx,
                            BinaryKind::Antigravity,
                            "Antigravity status unavailable.",
                            cx,
                        )),
                )
            })
    }

    pub fn dump(&self, cx: &App) -> Value {
        let antigravity = providers(&self.ctx, cx).antigravity;
        let available = self.models(cx);
        let store = self.ctx.settings.read(cx);
        let installed = self.installed(cx);
        json!({
            "installed": installed,
            "status": self.status(cx),
            "probe": self.probe.as_ref().map(|q| {
                let q = q.read(cx);
                query_dump(q, json!(q.last().map(|p| json!({
                    "signedIn": p.signed_in,
                    "method": p.method,
                    "account": p.account,
                    "models": p.models.iter().map(|m| &m.id).collect::<Vec<_>>(),
                }))))
            }),
            "redetect": self.redetect.dump(),
            "selectedModels": antigravity.selected_models,
            "effective": effective(&antigravity, &available),
            "defaultModel": antigravity.default_model,
            "defaultEffort": antigravity.default_effort,
            "commitModel": antigravity.commit_model,
            "commitEffort": antigravity.commit_effort,
            "commitShip": commit_ship_dump(&self.ctx, HarnessTab::Antigravity, cx),
            "advanced": self.advanced.unwrap_or(!installed),
            "revealFailed": self.reveal_failed,
            "binary": self.binary.read(cx).dump(cx),
            "picker": self.picker.as_ref().and_then(|p| p.upgrade()).map(|p| p.read(cx).dump(cx)),
            "pending": store.pending(),
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}

impl Render for AntigravityTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let installed = self.installed(cx);
        self.probe(cx);
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .children(error_note(self.ctx.settings.read(cx).error.as_ref(), cx))
            .child(intro(
                "ag",
                "Antigravity",
                "Google's coding agent",
                "settings:harness:antigravity:docs",
                DOCS_URL,
                cx,
            ))
            .when(!installed, |el| el.child(self.advanced_card(false, cx)))
            .when(installed, |el| el.child(self.auth_card(cx)))
            .when(installed && !self.models(cx).is_empty(), |el| {
                el.child(self.defaults_card(cx))
            })
            .child(self.commit_card(cx))
            .child(self.models_card(installed, cx))
            .when(installed, |el| el.child(self.advanced_card(true, cx)))
    }
}

type Field = fn(&mut AntigravitySettings, Option<String>);

fn effective(antigravity: &AntigravitySettings, available: &[AntigravityModel]) -> Vec<String> {
    if antigravity.selected_models.is_empty() {
        available.iter().map(|m| m.id.clone()).collect()
    } else {
        antigravity.selected_models.clone()
    }
}

fn set_selected(ctx: &Ctx, next: Vec<String>, available: &[AntigravityModel], cx: &mut App) {
    let offered: HashSet<String> = available
        .iter()
        .filter(|m| next.contains(&m.id))
        .flat_map(|m| m.supported_efforts.iter().cloned())
        .collect();
    patch(ctx, cx, move |p| {
        let a = &mut p.antigravity;
        let selected = |m: &String| next.contains(m);
        let effort = |e: &String| offered.is_empty() || offered.contains(e);
        a.selected_models = next.clone();
        a.default_model = a.default_model.take().filter(selected);
        a.commit_model = a.commit_model.take().filter(selected);
        a.default_effort = a.default_effort.take().filter(effort);
        a.commit_effort = a.commit_effort.take().filter(effort);
    });
}

fn set(ctx: &Ctx, field: Field) -> Pick {
    let ctx = ctx.clone();
    ui::pick(move |v, _, cx| {
        let v = (!v.is_empty()).then(|| v.to_string());
        patch(&ctx, cx, move |p| field(&mut p.antigravity, v.clone()));
    })
}
