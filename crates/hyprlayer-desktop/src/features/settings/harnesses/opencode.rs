//! OpenCode (`OpenCodeHarnessTab.tsx`): the providers OpenCode can use (keys and sign-ins in its
//! `auth.json`), the models the composer offers, their defaults, and installing OpenCode.

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, WeakEntity, Window,
};
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::opencode::config::{OpencodeAuthEntry, OpencodeSignInMethod};
use hyprlayer_core::opencode::support::opencode_provider_is_supported as is_supported_provider;
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_ui::badge::{badge, Tone};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::super::binaries::BinaryCard;
use super::super::ui::{self, Choice};
use super::super::{Ctx, HarnessTab};
use super::models_dialog::{self, Group, OnSave, Picker, Row, Spec};
use super::providers_dialog::{self, ProviderPicker};
use super::sign_in::{self, Settles, SignIn};
use super::{
    binary, binary_card, commit_ship, commit_ship_dump, counted_title, disclosure, docs,
    error_note, install_badge, installed, intro, is_free_model, item_row, link, loading, on,
    on_pick, patch, primary, providers, query, query_dump, refresh_settings, reveal_binary, Op,
};
use crate::catalog::{opencode_catalog, unique};
use crate::query::Query;
use crate::settings_store as store;

const DOCS_URL: &str = "https://opencode.ai/docs";
const ID: &str = "settings:harness:opencode";

pub struct OpenCodeTab {
    ctx: Ctx,
    catalog: Entity<Query<(), OpencodeCatalog>>,
    auth: Entity<Query<(), Vec<OpencodeAuthEntry>>>,
    /// Built once OpenCode is installed.
    methods: Option<Entity<Query<(), Vec<OpencodeSignInMethod>>>>,
    set_default: Op,
    remove: Op,
    removing: Option<String>,
    install: Op,
    redetect: Op,
    /// `opencode_catalog(true)` in flight.
    refreshing: bool,
    advanced: Option<bool>,
    /// The last "Open in Finder" failure, for the state dump.
    reveal_failed: Option<String>,
    binary: Entity<BinaryCard>,
    picker: Option<WeakEntity<Picker>>,
    provider_picker: Option<WeakEntity<ProviderPicker>>,
    sign_in: Option<WeakEntity<SignIn>>,
}

impl OpenCodeTab {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let catalog = opencode_catalog(&ctx.connection, &ctx.io, cx);
        let auth = query(
            ctx,
            &[],
            |c| async move { c.opencode_auth_list().await },
            cx,
        );
        // Reading it spawns nothing: it is `auth.json`.
        auth.update(cx, |q, cx| q.reread_on_focus(|_| Duration::ZERO, cx));
        // A refresh that lands while "Add models" is open reaches its lists.
        cx.observe(&catalog, |this: &mut Self, _, cx| {
            if let Some(picker) = this.picker.as_ref().and_then(|p| p.upgrade()) {
                let groups = this.groups(cx);
                picker.update(cx, |p, cx| p.set_groups(groups, cx));
            }
            cx.notify();
        })
        .detach();
        cx.observe(&auth, |_, _, cx| cx.notify()).detach();
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        Self {
            ctx: ctx.clone(),
            catalog,
            auth,
            methods: None,
            set_default: Op::default(),
            remove: Op::default(),
            removing: None,
            install: Op::default(),
            redetect: Op::default(),
            refreshing: false,
            advanced: None,
            reveal_failed: None,
            binary: cx.new(|cx| BinaryCard::new(ctx, BinaryKind::OpenCode, window, cx)),
            picker: None,
            provider_picker: None,
            sign_in: None,
        }
    }

    fn installed(&self, cx: &App) -> bool {
        installed(binary(&self.ctx, BinaryKind::OpenCode, cx).as_ref())
    }

    fn settles(&self) -> Settles {
        Settles {
            auth: self.auth.clone(),
            catalog: self.catalog.clone(),
        }
    }

    fn ensure_methods(&mut self, cx: &mut Context<Self>) {
        if self.methods.is_none() && self.installed(cx) {
            let q = query(
                &self.ctx,
                &[],
                |c| async move { c.opencode_sign_in_methods().await },
                cx,
            );
            cx.observe(&q, |_, _, cx| cx.notify()).detach();
            self.methods = Some(q);
        }
    }

    fn methods_for(&self, provider: &str, cx: &App) -> Vec<OpencodeSignInMethod> {
        self.methods
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .map(|all| {
                all.iter()
                    .filter(|m| m.provider.eq_ignore_ascii_case(provider))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn catalog_providers(
        &self,
        cx: &App,
    ) -> Vec<hyprlayer_core::opencode::catalog::CatalogProvider> {
        self.catalog
            .read(cx)
            .last()
            .map(|c| c.providers.clone())
            .unwrap_or_default()
    }

    fn provider_name(&self, id: &str, cx: &App) -> String {
        self.catalog
            .read(cx)
            .last()
            .and_then(|c| c.providers.iter().find(|p| p.id.eq_ignore_ascii_case(id)))
            .map_or_else(|| id.to_string(), |p| p.name.clone())
    }

    fn model_name(&self, id: &str, cx: &App) -> String {
        self.catalog
            .read(cx)
            .last()
            .and_then(|c| {
                c.providers.iter().find_map(|p| {
                    let model = id.strip_prefix(p.id.as_str())?.strip_prefix('/')?;
                    p.models
                        .iter()
                        .find(|m| m.id == model)
                        .map(|m| m.name.clone())
                })
            })
            .unwrap_or_else(|| id.to_string())
    }

    /// Supported providers with a key or sign-in, by catalog id.
    fn configured(&self, cx: &App) -> Vec<String> {
        let providers = self.catalog_providers(cx);
        unique(
            self.auth
                .read(cx)
                .last()
                .into_iter()
                .flatten()
                .filter(|e| is_supported_provider(&e.provider))
                .map(|e| {
                    providers
                        .iter()
                        .find(|p| p.id.eq_ignore_ascii_case(&e.provider))
                        .map_or_else(|| e.provider.to_lowercase(), |p| p.id.clone())
                }),
        )
    }

    /// `ModelPickerModal`: configured providers first; others offer only their free models.
    fn groups(&self, cx: &App) -> Vec<Group> {
        let configured = self.configured(cx);
        let (usable, rest): (Vec<_>, Vec<_>) = self
            .catalog_providers(cx)
            .into_iter()
            .map(|p| {
                let usable = configured.is_empty() || configured.contains(&p.id);
                let models = p
                    .models
                    .iter()
                    .filter(|_| p.available != Some(false))
                    .filter(|m| usable || is_free_model(&m.id))
                    .map(|m| Row {
                        id: format!("{}/{}", p.id, m.id),
                        name: m.name.clone(),
                        detail: None,
                    })
                    .collect();
                (
                    usable,
                    Group {
                        key: p.id.clone(),
                        label: Some(p.name.clone()),
                        models,
                    },
                )
            })
            .filter(|(_, g)| !g.models.is_empty())
            .partition(|(usable, _)| *usable);
        usable.into_iter().chain(rest).map(|(_, g)| g).collect()
    }

    fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        crate::services::call_on(
            &self.ctx.connection,
            &self.ctx.io,
            |c| async move { c.opencode_catalog(true).await },
            |this: &mut Self, result, cx| {
                this.refreshing = false;
                if result.is_ok() {
                    this.catalog.update(cx, |q, cx| q.invalidate(cx));
                }
                cx.notify();
            },
            cx,
        );
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_catalog(cx);
        let spec = Spec {
            id: format!("{ID}:picker"),
            search: "Filter models",
            empty: "No models available.",
            groups: self.groups(cx),
            selected: providers(&self.ctx, cx).opencode.selected_models,
            custom: None,
            all: None,
        };
        let this = cx.weak_entity();
        let on_save: OnSave = Rc::new(move |next, _, cx| {
            let _ = this.update(cx, |t, cx| t.set_selected(next, cx));
        });
        self.picker = Some(models_dialog::open(spec, on_save, window, cx));
    }

    /// Dropping the default model from the list also clears it in OpenCode's own config.
    fn set_selected(&mut self, next: Vec<String>, cx: &mut Context<Self>) {
        let default = providers(&self.ctx, cx).opencode.default_model;
        let clears = default.as_ref().is_some_and(|d| !next.contains(d));
        patch(&self.ctx, cx, move |p| {
            let o = &mut p.opencode;
            o.selected_models = next.clone();
            o.default_model = o.default_model.take().filter(|d| next.contains(d));
        });
        if clears {
            // Queued behind any default write in flight, so the clear is never dropped.
            self.set_default.start();
            self.send_default_model(None, cx);
        }
    }

    fn set_default_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        if self.set_default.start() {
            self.send_default_model(model, cx);
        }
    }

    fn send_default_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        store::write(
            &self.ctx.settings,
            move |c| async move { c.set_opencode_default_model(model).await },
            |this: &mut Self, result, cx| {
                this.set_default.land(result);
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn remove_provider(&mut self, provider: String, cx: &mut Context<Self>) {
        if !self.remove.start() {
            return;
        }
        self.removing = Some(provider.clone());
        crate::services::call_on(
            &self.ctx.connection,
            &self.ctx.io,
            move |c| async move { c.opencode_remove_provider(provider).await },
            |this: &mut Self, result, cx| {
                this.removing = None;
                if this.remove.land(result).is_some() {
                    this.auth.update(cx, |q, cx| q.invalidate(cx));
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        if !self.install.start() {
            return;
        }
        crate::services::call_on(
            &self.ctx.connection,
            &self.ctx.io,
            |c| async move { c.install_opencode().await },
            |this: &mut Self, result, cx| {
                this.install.land(result);
                refresh_settings(&this.ctx, cx);
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn redetect(&mut self, cx: &mut Context<Self>) {
        self.refresh_catalog(cx);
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

    fn open_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let methods = self
            .methods
            .as_ref()
            .and_then(|q| q.read(cx).last().cloned())
            .unwrap_or_default();
        self.provider_picker = Some(providers_dialog::open(
            &self.ctx,
            self.catalog_providers(cx),
            self.configured(cx),
            methods,
            self.settles(),
            window,
            cx,
        ));
    }

    fn open_sign_in(&mut self, provider: &str, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.provider_name(provider, cx);
        let methods = self.methods_for(provider, cx);
        self.sign_in = Some(sign_in::open(
            &self.ctx,
            name,
            methods,
            self.settles(),
            1,
            window,
            cx,
        ));
    }

    fn providers_card(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let configured = self.configured(cx);
        let entries = self.auth.read(cx).last().cloned().unwrap_or_default();
        let rows = entries.into_iter().map(|e| {
            let supported = is_supported_provider(&e.provider);
            let remedy = e.remedy.clone().filter(|_| supported);
            let can_sign_in = remedy.is_some() && !self.methods_for(&e.provider, cx).is_empty();
            let badge = match (supported, remedy.is_some(), e.kind.as_str()) {
                (false, _, _) => badge("unsupported", Tone::Warn, cx),
                (true, true, _) => badge("not usable", Tone::Warn, cx),
                (true, false, "signIn") => badge("signed in", Tone::Dim, cx),
                (true, false, _) => badge("key set", Tone::Dim, cx),
            };
            let removing = self.removing.as_deref() == Some(e.provider.as_str());
            let (sign_in, remove) = (e.provider.clone(), e.provider.clone());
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
                                .typed(Type::Body)
                                .text_color(t.ink)
                                .truncate()
                                .child(self.provider_name(&e.provider, cx)),
                        )
                        .when_some(remedy, |el, r| {
                            el.child(div().typed(Type::Ui).text_color(t.warn_ink).child(r))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(zpx(12.0))
                        .when(can_sign_in, |el| {
                            el.child(ui::button(
                                format!("{ID}:provider:{}:sign-in", e.provider),
                                "Sign in",
                                false,
                                on(&this, move |t, window, cx| {
                                    t.open_sign_in(&sign_in, window, cx)
                                }),
                                cx,
                            ))
                        })
                        .child(badge)
                        .child(link(
                            format!("{ID}:provider:{}:remove", e.provider),
                            "",
                            Some(Key::Close),
                            self.remove.busy || removing,
                            on(&this, move |t, _, cx| t.remove_provider(remove.clone(), cx)),
                            cx,
                        )),
                )
        });
        ui::card(cx)
            .gap(zpx(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(counted_title(
                        "Providers",
                        format!("{} configured", configured.len()),
                        cx,
                    ))
                    .child(ui::icon_label_button(
                        format!("{ID}:providers:add"),
                        Some(Key::Add),
                        "Add provider",
                        false,
                        on(&this, |t, window, cx| t.open_providers(window, cx)),
                        cx,
                    )),
            )
            .when(configured.is_empty(), |el| {
                el.child(ui::copy(
                    "No supported providers configured yet. Add one to use its models with OpenCode.",
                    cx,
                ))
            })
            .child(div().flex().flex_col().gap(zpx(6.0)).children(rows))
            .children(error_note(self.remove.error.as_ref(), cx))
    }

    fn models_card(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let opencode = providers(&self.ctx, cx).opencode;
        let selected = opencode.selected_models.clone();
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(counted_title(
                "Models",
                format!("{} selected", selected.len()),
                cx,
            ))
            .child(ui::icon_label_button(
                format!("{ID}:models:add"),
                Some(Key::Add),
                "Add models",
                loading(self.catalog.read(cx)),
                on(&this, |t, window, cx| t.open_picker(window, cx)),
                cx,
            ));
        let card = ui::card(cx).gap(zpx(12.0)).child(header);
        if selected.is_empty() {
            return card.child(ui::copy(
                "No models selected yet. Add the models you want available in the composer.",
                cx,
            ));
        }
        let rows = selected.iter().map(|id| {
            let next: Vec<String> = selected.iter().filter(|m| *m != id).cloned().collect();
            item_row(
                format!("{ID}:models:remove:{id}"),
                self.model_name(id, cx),
                Some(id.clone()),
                Vec::new(),
                on(&this, move |t, _, cx| t.set_selected(next.clone(), cx)),
                cx,
            )
        });
        let default = opencode.default_model.clone();
        card.child(div().flex().flex_col().gap(zpx(6.0)).children(rows))
            .child(div().flex().flex_col().pt(zpx(6.0)).child(ui::row(
                "Default model",
                None,
                ui::select(
                    format!("{ID}:default-model"),
                    opencode.default_model.as_deref().unwrap_or(""),
                    self.choices(&selected, cx),
                    self.set_default.busy,
                    &self.ctx.menus,
                    on_pick(&this, move |t, v, _, cx| {
                        let v = (!v.is_empty()).then(|| v.to_string());
                        if v != default {
                            t.set_default_model(v, cx);
                        }
                    }),
                    cx,
                ),
                cx,
            )))
    }

    /// "OpenCode default", then the selected models.
    fn choices(&self, selected: &[String], cx: &App) -> Vec<Choice> {
        std::iter::once(Choice::new("", "OpenCode default"))
            .chain(
                selected
                    .iter()
                    .map(|id| Choice::new(id.clone(), self.model_name(id, cx))),
            )
            .collect()
    }

    fn commit_card(&self, cx: &App) -> Div {
        let opencode = providers(&self.ctx, cx).opencode;
        let ctx = self.ctx.clone();
        commit_ship(
            &self.ctx,
            HarnessTab::Opencode,
            "Model",
            || {
                ui::select(
                    format!("{ID}:commit-model"),
                    opencode.commit_model.as_deref().unwrap_or(""),
                    self.choices(&opencode.selected_models, cx),
                    false,
                    &self.ctx.menus,
                    ui::pick(move |v, _, cx| {
                        let v = (!v.is_empty()).then(|| v.to_string());
                        patch(&ctx, cx, move |p| p.opencode.commit_model = v.clone());
                    }),
                    cx,
                )
                .w(zpx(224.0))
                .into_any_element()
            },
            cx,
        )
    }

    fn advanced_card(&self, installed: bool, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let open = self.advanced.unwrap_or(!installed);
        let status = binary(&self.ctx, BinaryKind::OpenCode, cx);
        ui::card(cx)
            .gap(zpx(12.0))
            .child(disclosure(
                format!("{ID}:advanced"),
                if installed {
                    "Advanced"
                } else {
                    "Install OpenCode"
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
                            format!("{ID}:advanced:reveal"),
                            status.as_ref(),
                            &this,
                            |t: &mut Self| &mut t.reveal_failed,
                            cx,
                        ))
                        .child(docs(format!("{ID}:advanced:docs"), DOCS_URL, cx))
                        .child(div().flex_1())
                        .child(link(
                            format!("{ID}:redetect"),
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
                    el.child(primary(
                        format!("{ID}:install"),
                        if self.install.busy {
                            "Installing OpenCode…"
                        } else {
                            "Install OpenCode"
                        },
                        self.install.busy,
                        on(&this, |t, _, cx| t.install(cx)),
                        cx,
                    ))
                    .when(self.install.busy, |el| {
                        el.child(ui::copy(
                            "Downloading and installing. This can take a minute.",
                            cx,
                        ))
                    })
                    .children(error_note(self.install.error.as_ref(), cx))
                })
                .children(error_note(self.redetect.error.as_ref(), cx))
                .child(
                    div()
                        .child(
                            ui::copy("Override the auto-detected OpenCode executable.", cx)
                                .mb(zpx(8.0)),
                        )
                        .child(binary_card(
                            &self.binary,
                            &self.ctx,
                            BinaryKind::OpenCode,
                            "OpenCode status unavailable.",
                            cx,
                        )),
                )
            })
    }

    pub fn dump(&self, cx: &App) -> Value {
        let opencode = providers(&self.ctx, cx).opencode;
        let store = self.ctx.settings.read(cx);
        let installed = self.installed(cx);
        let catalog = self.catalog.read(cx);
        let auth = self.auth.read(cx);
        json!({
            "installed": installed,
            "catalog": query_dump(catalog, json!(catalog.last().map(|c| c.providers.len()))),
            "auth": query_dump(auth, json!(auth.last())),
            "methods": self.methods.as_ref().map(|q| {
                let q = q.read(cx);
                query_dump(q, json!(q.last()))
            }),
            "configured": self.configured(cx),
            "selectedModels": opencode.selected_models,
            "defaultModel": opencode.default_model,
            "commitModel": opencode.commit_model,
            "commitShip": commit_ship_dump(&self.ctx, HarnessTab::Opencode, cx),
            "setDefault": self.set_default.dump(),
            "remove": self.remove.dump(),
            "removing": self.removing,
            "install": self.install.dump(),
            "redetect": self.redetect.dump(),
            "refreshingCatalog": self.refreshing,
            "advanced": self.advanced.unwrap_or(!installed),
            "revealFailed": self.reveal_failed,
            "binary": self.binary.read(cx).dump(cx),
            "picker": self.picker.as_ref().and_then(|p| p.upgrade()).map(|p| p.read(cx).dump(cx)),
            "providerPicker": self.provider_picker.as_ref().and_then(|p| p.upgrade()).map(|p| p.read(cx).dump(cx)),
            "signIn": self.sign_in.as_ref().and_then(|s| s.upgrade()).map(|s| s.read(cx).dump(cx)),
            "pending": store.pending(),
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}

impl Render for OpenCodeTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_methods(cx);
        let installed = self.installed(cx);
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .children(error_note(self.ctx.settings.read(cx).error.as_ref(), cx))
            .children(error_note(self.set_default.error.as_ref(), cx))
            .children(error_note(self.auth.read(cx).error(), cx))
            .child(intro(
                "oc",
                "OpenCode",
                "The open source AI coding agent",
                format!("{ID}:docs"),
                DOCS_URL,
                cx,
            ))
            .when(!installed, |el| el.child(self.advanced_card(false, cx)))
            .child(self.providers_card(cx))
            .child(self.models_card(cx))
            .child(self.commit_card(cx))
            .when(installed, |el| el.child(self.advanced_card(true, cx)))
    }
}
