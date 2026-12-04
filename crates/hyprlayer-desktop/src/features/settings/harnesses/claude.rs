//! Claude Code (`ClaudeHarnessTab.tsx`): sign-in mode, API key and routing, Chrome, the defaults
//! for new chats and the models the composer lists. All of it is `providers.claude`.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, WeakEntity, Window,
};
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::providers::ClaudeAuthStatus;
use hyprlayer_core::settings::{ClaudeSettings, ProviderSettings};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::super::binaries::BinaryCard;
use super::super::ui::Click;
use super::super::ui::{self, Committed, Field, Pick};
use super::super::Ctx;
use super::super::HarnessTab;
use super::models::{detail, effort_choices, model_choices, name};
use super::models_dialog::{self, Group, OnSave, Picker, Row, Spec};
use super::{
    attempt, auth_card, binary_card, counted_title, detail_rows, disclosure, docs, error_note,
    item_row, link, loading, login, login_button, on, on_pick, patch, patch_sign_in, primary,
    providers, query, query_dump, reauth, spinning,
};
use crate::catalog::{
    claude_models, claude_probe, known_model_keys, model_option, normalize_visible_model_keys,
    ModelOption, DEFAULT_EFFORT_KEY, DEFAULT_MODEL_KEY,
};
use crate::effects::Effect;
use crate::query::{sign_in_stale, Query};

const CHROME_DOCS: &str = "https://code.claude.com/docs/en/chrome";
const CLAUDE_SETTINGS_REL: &str = ".claude/settings.json";
const DEFAULT_APP: &str = "__default__";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Cli,
    ApiKey,
}

impl Mode {
    fn of(c: &ClaudeSettings) -> Self {
        match c.auth_mode.as_deref() {
            Some("apiKey") => Self::ApiKey,
            _ => Self::Cli,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::ApiKey => "apiKey",
        }
    }
}

pub struct ClaudeTab {
    ctx: Ctx,
    probe: Entity<Query<(), ClaudeProbe>>,
    /// Built once the CLI panel shows: it runs `claude auth status`.
    status: Option<Entity<Query<(), ClaudeAuthStatus>>>,
    key: Entity<Field>,
    base_url: Entity<Field>,
    advanced: bool,
    /// The last Claude settings open's failure, for the state dump.
    open_failed: Option<String>,
    binary: Entity<BinaryCard>,
    picker: Option<WeakEntity<Picker>>,
}

impl ClaudeTab {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let claude = providers(ctx, cx).claude;
        let key = cx.new(|cx| {
            Field::new(
                claude.api_key.as_deref().unwrap_or(""),
                "sk-ant-…",
                true,
                window,
                cx,
            )
        });
        let base_url = cx.new(|cx| {
            Field::new(
                claude.base_url.as_deref().unwrap_or(""),
                "https://api.anthropic.com",
                false,
                window,
                cx,
            )
        });
        cx.subscribe(&key, |this, _, Committed(text), cx| {
            this.save_key(text.clone(), false, cx)
        })
        .detach();
        cx.subscribe(&base_url, |this, _, Committed(text), cx| {
            let url = text.trim().to_string();
            patch(&this.ctx, cx, move |p| {
                p.claude.base_url = (!url.is_empty()).then(|| url.clone())
            });
        })
        .detach();
        // Only a settled value: syncing to a queued one would drop the draft if its write fails.
        cx.observe_in(&ctx.settings, window, |this, settings, window, cx| {
            if settings.read(cx).pending() == 0 {
                let claude = providers(&this.ctx, cx).claude;
                let key = claude.api_key.unwrap_or_default();
                let url = claude.base_url.unwrap_or_default();
                this.key.update(cx, |f, cx| f.sync(&key, window, cx));
                this.base_url.update(cx, |f, cx| f.sync(&url, window, cx));
            }
            cx.notify();
        })
        .detach();
        let probe = claude_probe(&ctx.connection, &ctx.io, cx);
        Self {
            ctx: ctx.clone(),
            probe,
            status: None,
            key,
            base_url,
            advanced: false,
            open_failed: None,
            binary: cx.new(|cx| BinaryCard::new(ctx, BinaryKind::Claude, window, cx)),
            picker: None,
        }
    }

    fn catalog(&self, cx: &App) -> Vec<ModelOption> {
        claude_models(self.probe.read(cx).last().map(|p| p.models.as_slice()))
    }

    /// Only the Save button with a key counts as a sign-in, as in Tauri.
    fn save_key(&mut self, text: String, signing_in: bool, cx: &mut Context<Self>) {
        let key = text.trim().to_string();
        let signs_in = signing_in && !key.is_empty();
        let write = move |p: &mut ProviderSettings| {
            p.claude.api_key = (!key.is_empty()).then(|| key.clone())
        };
        match signs_in {
            true => patch_sign_in(&self.ctx, HarnessTab::Claude, cx, write),
            false => patch(&self.ctx, cx, write),
        }
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if Mode::of(&providers(&self.ctx, cx).claude) == mode {
            return;
        }
        let write = move |p: &mut ProviderSettings| p.claude.auth_mode = Some(mode.id().into());
        match mode {
            Mode::Cli => patch_sign_in(&self.ctx, HarnessTab::Claude, cx, write),
            Mode::ApiKey => patch(&self.ctx, cx, write),
        }
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let catalog = self.catalog(cx);
        let visible = providers(&self.ctx, cx).claude.visible_models;
        let listed: Vec<String> = catalog
            .iter()
            .filter(|m| !m.disabled)
            .map(|m| m.key.clone())
            .collect();
        let known = known_model_keys(&catalog);
        let custom: Vec<String> = visible
            .iter()
            .flatten()
            .filter(|k| !known.contains(k))
            .cloned()
            .collect();
        let row = |m: &ModelOption| Row {
            id: m.key.clone(),
            name: name(m),
            detail: Some(detail(m)),
        };
        let unlisted: Vec<Row> = catalog.iter().filter(|m| m.unlisted).map(row).collect();
        let groups = [
            Some(Group {
                key: "listed".into(),
                label: None,
                models: catalog
                    .iter()
                    .filter(|m| !m.unlisted && !m.disabled)
                    .map(row)
                    .collect(),
            }),
            (!unlisted.is_empty()).then(|| Group {
                key: "unlisted".into(),
                label: Some("Not listed by the CLI".into()),
                models: unlisted,
            }),
            (!custom.is_empty()).then(|| Group {
                key: "custom".into(),
                label: Some("Custom".into()),
                models: custom
                    .iter()
                    .map(|k| Row {
                        id: k.clone(),
                        name: k.clone(),
                        detail: None,
                    })
                    .collect(),
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let spec = Spec {
            id: "settings:harness:claude:picker".into(),
            search: "Filter Claude Code models",
            empty: "No models available.",
            groups,
            selected: visible.unwrap_or_else(|| listed.clone()),
            custom: Some("Add a model ID (e.g. claude-opus-4-7-20260115)"),
            all: Some(listed.into_iter().chain(custom).collect()),
        };
        let ctx = self.ctx.clone();
        let on_save: OnSave = Rc::new(move |next, _, cx| set_visible(&ctx, &next, &catalog, cx));
        self.picker = Some(models_dialog::open(spec, on_save, window, cx));
    }

    fn cli_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let status = self
            .status
            .get_or_insert_with(|| {
                let q = query(
                    &self.ctx,
                    &[],
                    |c| async move { c.claude_auth_status().await },
                    cx,
                );
                q.update(cx, |q, cx| {
                    q.reread_on_focus(|s| sign_in_stale(s.connected), cx)
                });
                cx.observe(&q, |_, _, cx| cx.notify()).detach();
                q
            })
            .clone();
        let q = status.read(cx);
        let data = q.last().cloned();
        let connected = data.as_ref().is_some_and(|d| d.connected);
        let badge = match (loading(q), connected) {
            (true, _) => spinning("Checking…", cx),
            (false, true) => ui::badge("Connected", ui::Tone::Ok, cx),
            (false, false) => ui::badge("Not signed in", ui::Tone::Warn, cx),
        };
        let refresh = {
            let status = status.clone();
            ui::click(move |_, cx| status.update(cx, |q, cx| q.invalidate(cx)))
        };
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(zpx(8.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(badge)
                    .child(link(
                        "settings:harness:claude:refresh",
                        "Refresh",
                        Some(Key::Retry),
                        false,
                        refresh,
                        cx,
                    )),
            )
            .when_some(data.filter(|d| d.connected), |el, d| {
                el.child(detail_rows(
                    &[
                        ("Provider", d.provider),
                        ("Plan", d.plan),
                        ("Org", d.org),
                        ("Account", d.account),
                    ],
                    cx,
                ))
            })
            .children(error_note(q.error(), cx))
            .child(login_button(
                "settings:harness:claude:login",
                "Run claude login",
                self.run_login(&status),
                cx,
            ))
    }

    fn run_login(&self, status: &Entity<Query<(), ClaudeAuthStatus>>) -> Click {
        let (ctx, status) = (self.ctx.clone(), status.clone());
        ui::click(move |window, cx| {
            let (done, status) = (ctx.clone(), status.clone());
            let spec = login::Spec {
                title: "Sign in to Claude Code",
                command: "claude auth login",
                tail: "in a terminal.",
            };
            let signed_in = move |cx: &mut App| {
                status.update(cx, |q, cx| q.invalidate(cx));
                reauth::succeeded(&done, HarnessTab::Claude, cx);
            };
            login::open(&ctx, spec, signed_in, window, cx);
        })
    }

    fn api_key_panel(&self, claude: &ClaudeSettings, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let dirty = self.key.read(cx).dirty(cx);
        let ctx = self.ctx.clone();
        let bedrock = claude.use_bedrock;
        let vertex = claude.use_vertex;
        let flip = move |set: fn(&mut ClaudeSettings, bool), on: bool| {
            let ctx = ctx.clone();
            ui::click(move |_, cx| patch(&ctx, cx, move |p| set(&mut p.claude, !on)))
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(label("Anthropic API key", cx))
            .child(
                div()
                    .flex()
                    .gap(zpx(8.0))
                    .child(ui::field(
                        "settings:harness:claude:api-key",
                        &self.key,
                        360.0,
                    ))
                    .child(primary(
                        "settings:harness:claude:api-key:save",
                        "Save",
                        !dirty,
                        on(&this, |t, _, cx| {
                            let text = t.key.read(cx).text(cx);
                            t.save_key(text, true, cx);
                        }),
                        cx,
                    )),
            )
            .child(ui::copy(
                "Injected as ANTHROPIC_API_KEY. Stored locally.",
                cx,
            ))
            .child(
                div()
                    .pt(zpx(8.0))
                    .child(label("Base URL (optional, for a proxy/gateway)", cx)),
            )
            .child(ui::field(
                "settings:harness:claude:base-url",
                &self.base_url,
                360.0,
            ))
            .child(ui::row(
                "Route through Amazon Bedrock",
                Some("Sets CLAUDE_CODE_USE_BEDROCK; uses your AWS credentials."),
                ui::switch(
                    "settings:harness:claude:bedrock",
                    bedrock,
                    false,
                    flip(|c, v| c.use_bedrock = v, bedrock),
                    cx,
                ),
                cx,
            ))
            .child(ui::row(
                "Route through Google Vertex",
                Some("Sets CLAUDE_CODE_USE_VERTEX; uses your GCP credentials."),
                ui::switch(
                    "settings:harness:claude:vertex",
                    vertex,
                    false,
                    flip(|c, v| c.use_vertex = v, vertex),
                    cx,
                ),
                cx,
            ))
    }

    fn defaults_card(&self, claude: &ClaudeSettings, catalog: &[ModelOption], cx: &App) -> Div {
        let menus = &self.ctx.menus;
        let pair = |a, b| div().flex().gap(zpx(8.0)).child(a).child(b);
        let model = claude.default_model.as_deref().unwrap_or(DEFAULT_MODEL_KEY);
        let effort = claude
            .default_effort
            .as_deref()
            .unwrap_or(DEFAULT_EFFORT_KEY);
        let commit = claude.commit_model.as_deref().unwrap_or("sonnet");
        let commit_effort = claude.commit_effort.as_deref().unwrap_or("medium");
        let plan = claude.default_plan_mode;
        let ctx = self.ctx.clone();
        ui::card(cx)
            .child(ui::card_title("Defaults", cx).mb(zpx(12.0)))
            .child(ui::card_desc(
                "Defaults for new chats. Overridable per tab in the composer.",
                cx,
            ))
            .child(
                ui::rows(
                    [
                        ui::row(
                            "Default model",
                            None,
                            pair(
                                ui::select(
                                    "settings:harness:claude:default-model",
                                    model,
                                    model_choices(catalog),
                                    false,
                                    menus,
                                    set(&self.ctx, model, |c, v| c.default_model = v),
                                    cx,
                                )
                                .w(zpx(144.0)),
                                ui::select(
                                    "settings:harness:claude:default-effort",
                                    effort,
                                    effort_choices(),
                                    false,
                                    menus,
                                    set(&self.ctx, effort, |c, v| c.default_effort = v),
                                    cx,
                                )
                                .w(zpx(128.0)),
                            ),
                            cx,
                        )
                        .into_any_element(),
                        ui::row(
                            "Commit & Ship model",
                            Some("A cheaper model + reasoning for the Commit and Ship agents."),
                            pair(
                                ui::select(
                                    "settings:harness:claude:commit-model",
                                    commit,
                                    model_choices(catalog),
                                    false,
                                    menus,
                                    set(&self.ctx, commit, |c, v| c.commit_model = v),
                                    cx,
                                )
                                .w(zpx(144.0)),
                                ui::select(
                                    "settings:harness:claude:commit-effort",
                                    commit_effort,
                                    effort_choices(),
                                    false,
                                    menus,
                                    set(&self.ctx, commit_effort, |c, v| c.commit_effort = v),
                                    cx,
                                )
                                .w(zpx(128.0)),
                            ),
                            cx,
                        )
                        .into_any_element(),
                        ui::row(
                            "Default to plan mode",
                            None,
                            ui::switch(
                                "settings:harness:claude:plan-mode",
                                plan,
                                false,
                                ui::click(move |_, cx| {
                                    patch(&ctx, cx, move |p| p.claude.default_plan_mode = !plan)
                                }),
                                cx,
                            ),
                            cx,
                        )
                        .into_any_element(),
                    ],
                    cx,
                )
                .mt(zpx(12.0)),
            )
    }

    fn models_card(
        &self,
        claude: &ClaudeSettings,
        catalog: &[ModelOption],
        cx: &mut Context<Self>,
    ) -> Div {
        let this = cx.weak_entity();
        let known = known_model_keys(catalog);
        let explicit = shown_keys(claude, catalog);
        let rows = explicit.iter().map(|k| {
            let m = model_option(k, catalog);
            let badges = [
                (!known.contains(&m.key), "custom", ui::Tone::Dim),
                (m.unlisted, "unlisted", ui::Tone::Dim),
                (m.disabled, "disabled by org policy", ui::Tone::Warn),
            ]
            .into_iter()
            .filter(|(shown, ..)| *shown)
            .map(|(_, text, tone)| ui::badge(text, tone, cx))
            .collect();
            let next: Vec<String> = explicit.iter().filter(|e| *e != k).cloned().collect();
            let (ctx, catalog) = (self.ctx.clone(), catalog.to_vec());
            item_row(
                format!("settings:harness:claude:models:remove:{k}"),
                name(&m),
                Some(detail(&m)),
                badges,
                ui::click(move |_, cx| set_visible(&ctx, &next, &catalog, cx)),
                cx,
            )
        });
        let ctx = self.ctx.clone();
        ui::card(cx)
            .gap(zpx(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(counted_title(
                        "Models visible in composer",
                        format!("{} selected", explicit.len()),
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .when(claude.visible_models.is_some(), |el| {
                                el.child(link(
                                    "settings:harness:claude:models:reset",
                                    "Reset to default",
                                    None,
                                    false,
                                    ui::click(move |_, cx| {
                                        patch(&ctx, cx, |p| p.claude.visible_models = None)
                                    }),
                                    cx,
                                ))
                            })
                            .child(ui::icon_label_button(
                                "settings:harness:claude:models:add",
                                Some(Key::Add),
                                "Add models",
                                false,
                                on(&this, |t, window, cx| t.open_picker(window, cx)),
                                cx,
                            )),
                    ),
            )
            .map(|el| {
                if explicit.is_empty() {
                    el.child(ui::copy(
                        "No models selected, so the composer's Claude group is empty.",
                        cx,
                    ))
                } else {
                    el.child(div().flex().flex_col().gap(zpx(6.0)).children(rows))
                }
            })
    }

    fn advanced_card(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        ui::card(cx)
            .gap(zpx(12.0))
            .child(disclosure(
                "settings:harness:claude:advanced",
                "Advanced",
                self.advanced,
                on(&this, |t, _, cx| {
                    t.advanced = !t.advanced;
                    cx.notify();
                }),
                cx,
            ))
            .when(self.advanced, |el| {
                let t = tokens(cx);
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(zpx(16.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(zpx(16.0))
                                .child(
                                    div()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .typed(Type::Body)
                                                .text_color(t.ink)
                                                .child("Claude settings"),
                                        )
                                        .child(
                                            div()
                                                .mt(zpx(2.0))
                                                .truncate()
                                                .typed(Type::Meta)
                                                .text_color(t.ink_dim)
                                                .child(format!("~/{CLAUDE_SETTINGS_REL}")),
                                        ),
                                )
                                .child(self.open_in_editor(cx).w(zpx(160.0))),
                        )
                        .child(
                            div()
                                .pt(zpx(16.0))
                                .border_t_1()
                                .border_color(t.edge.opacity(0.5))
                                .child(
                                    ui::copy(
                                        "Override the auto-detected Claude Code executable.",
                                        cx,
                                    )
                                    .mb(zpx(8.0)),
                                )
                                .child(binary_card(
                                    &self.binary,
                                    &self.ctx,
                                    BinaryKind::Claude,
                                    "Claude Code status unavailable.",
                                    cx,
                                )),
                        ),
                )
            })
    }

    /// `OpenInEditor`: this machine's `~/.claude/settings.json` in the default app or a
    /// detected one. The select keeps showing "Open in…".
    fn open_in_editor(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let targets = self
            .ctx
            .nav
            .upgrade()
            .map(|nav| nav.read(cx).open_in.read(cx).openers())
            .unwrap_or_default();
        let choices = [
            ui::Choice {
                disabled: true,
                ..ui::Choice::new("", "Open in…")
            },
            ui::Choice::new(DEFAULT_APP, "Default app"),
        ]
        .into_iter()
        .chain(
            targets
                .into_iter()
                .filter_map(|t| Some(ui::Choice::new(t.open_with?, t.name))),
        )
        .collect();
        let home = self.ctx.connection.read(cx).config().home.clone();
        ui::select(
            "settings:harness:claude:settings-open",
            "",
            choices,
            false,
            &self.ctx.menus,
            on_pick(&cx.weak_entity(), move |t, v, _, cx| {
                let Some(home) = &home else {
                    log::warn!("no home directory to open {CLAUDE_SETTINGS_REL} from");
                    return;
                };
                let app = (v != DEFAULT_APP).then(|| v.to_string());
                t.open_failed = attempt(
                    Effect::OpenPath {
                        path: home.join(CLAUDE_SETTINGS_REL),
                        app,
                    },
                    cx,
                );
                cx.notify();
            }),
            cx,
        )
    }

    pub fn dump(&self, cx: &App) -> Value {
        let claude = providers(&self.ctx, cx).claude;
        let catalog = self.catalog(cx);
        let store = self.ctx.settings.read(cx);
        let key = self.key.read(cx);
        let probe = self.probe.read(cx);
        json!({
            "authMode": Mode::of(&claude).id(),
            "authStatus": self.status.as_ref().map(|q| {
                let q = q.read(cx);
                query_dump(q, json!(q.last()))
            }),
            "apiKey": {
                "saved": claude.api_key.as_deref().is_some_and(|k| !k.is_empty()),
                "draft": !key.text(cx).is_empty(),
                "dirty": key.dirty(cx),
            },
            "baseUrl": self.base_url.read(cx).dump(cx),
            "useBedrock": claude.use_bedrock,
            "useVertex": claude.use_vertex,
            "chromeEnabled": claude.chrome_enabled,
            "defaultModel": claude.default_model.as_deref().unwrap_or(DEFAULT_MODEL_KEY),
            "defaultEffort": claude.default_effort.as_deref().unwrap_or(DEFAULT_EFFORT_KEY),
            "commitModel": claude.commit_model.as_deref().unwrap_or("sonnet"),
            "commitEffort": claude.commit_effort.as_deref().unwrap_or("medium"),
            "defaultPlanMode": claude.default_plan_mode,
            "probe": query_dump(probe, json!(probe.last().map(|p| p.models.len()))),
            "catalog": catalog.iter().map(|m| &m.key).collect::<Vec<_>>(),
            "visibleModels": claude.visible_models,
            "shown": shown_keys(&claude, &catalog),
            "advanced": self.advanced,
            "openFailed": self.open_failed,
            "binary": self.binary.read(cx).dump(cx),
            "picker": self.picker.as_ref().and_then(|p| p.upgrade()).map(|p| p.read(cx).dump(cx)),
            "pending": store.pending(),
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}

impl Render for ClaudeTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let claude = providers(&self.ctx, cx).claude;
        let catalog = self.catalog(cx);
        let mode = Mode::of(&claude);
        let panel = match mode {
            Mode::Cli => self.cli_panel(cx),
            Mode::ApiKey => self.api_key_panel(&claude, cx),
        };
        let chrome = claude.chrome_enabled;
        let ctx = self.ctx.clone();
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .children(error_note(self.ctx.settings.read(cx).error.as_ref(), cx))
            .child(
                ui::card(cx)
                    .child(ui::card_title("Authentication", cx).mb(zpx(12.0)))
                    .child(
                        div()
                            .flex()
                            .gap(zpx(12.0))
                            .child(auth_card(
                                "settings:harness:claude:auth:cli",
                                "CLI",
                                "Sign in with your Claude subscription",
                                mode == Mode::Cli,
                                on(&this, |t, _, cx| t.set_mode(Mode::Cli, cx)),
                                cx,
                            ))
                            .child(auth_card(
                                "settings:harness:claude:auth:api-key",
                                "API key",
                                "Use an Anthropic API key (enterprise)",
                                mode == Mode::ApiKey,
                                on(&this, |t, _, cx| t.set_mode(Mode::ApiKey, cx)),
                                cx,
                            )),
                    )
                    .child(div().mt(zpx(16.0)).child(panel)),
            )
            .child(ui::card(cx).child(ui::row_with(
                "Use Claude Code with Chrome",
                Some(chrome_detail(cx).into_any_element()),
                ui::switch(
                    "settings:harness:claude:chrome",
                    chrome,
                    false,
                    ui::click(move |_, cx| {
                        patch(&ctx, cx, move |p| p.claude.chrome_enabled = !chrome)
                    }),
                    cx,
                ),
                cx,
            )))
            .child(self.defaults_card(&claude, &catalog, cx))
            .child(self.models_card(&claude, &catalog, cx))
            .child(self.advanced_card(cx))
    }
}

/// The copy names the extension in accent, then the Docs link, as Tauri's inline anchors.
fn chrome_detail(cx: &App) -> Div {
    const COPY: &str =
        "Let Claude Code control your Chrome browser. Requires the Claude in Chrome extension.";
    const NAME: &str = "Claude in Chrome";
    let t = tokens(cx);
    let at = COPY.find(NAME).unwrap_or(0);
    let accent = gpui::HighlightStyle {
        color: Some(t.accent),
        ..Default::default()
    };
    div()
        .flex()
        .flex_col()
        .items_start()
        .child(
            div().typed(Type::Ui).text_color(t.ink_dim).child(
                gpui::StyledText::new(COPY).with_highlights([(at..at + NAME.len(), accent)]),
            ),
        )
        .child(docs("settings:harness:claude:chrome:docs", CHROME_DOCS, cx).text_color(t.accent))
}

/// `visibleModels`, or every enabled catalog model while it's unset.
fn shown_keys(claude: &ClaudeSettings, catalog: &[ModelOption]) -> Vec<String> {
    claude.visible_models.clone().unwrap_or_else(|| {
        catalog
            .iter()
            .filter(|m| !m.disabled)
            .map(|m| m.key.clone())
            .collect()
    })
}

fn set_visible(ctx: &Ctx, next: &[String], catalog: &[ModelOption], cx: &mut App) {
    let next = normalize_visible_model_keys(next, catalog);
    patch(ctx, cx, move |p| {
        p.claude.visible_models = Some(next.clone())
    });
}

/// A select over one `ClaudeSettings` field; picking what it already shows writes nothing.
fn set(ctx: &Ctx, shown: &str, field: fn(&mut ClaudeSettings, Option<String>)) -> Pick {
    let (ctx, shown) = (ctx.clone(), shown.to_string());
    ui::pick(move |v, _, cx| {
        if v != shown {
            let v = v.to_string();
            patch(&ctx, cx, move |p| field(&mut p.claude, Some(v.clone())));
        }
    })
}

fn label(text: &'static str, cx: &App) -> Div {
    div()
        .typed(Type::Ui)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(tokens(cx).ink_dim)
        .child(text)
}
