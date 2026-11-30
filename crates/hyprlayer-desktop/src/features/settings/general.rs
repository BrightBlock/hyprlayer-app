//! General (`GeneralSettings.tsx`): the Hyprlayer card, the default harness, tab titles, recaps
//! and quitting.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Window,
};
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_ui::scale::zpx;
use serde_json::{json, Value};

use super::bundle::HyprlayerCard;
use super::models;
use super::store::Settings;
use super::ui::{self, click, pick};
use super::{Ctx, Tab};
use crate::query::Query;

const HARNESSES: [(&str, &str); 4] = [
    ("claude", "Claude Code"),
    ("codex", "Codex"),
    ("opencode", "OpenCode"),
    ("ollama", "Ollama"),
];

pub struct General {
    ctx: Ctx,
    hyprlayer: Entity<HyprlayerCard>,
    probe: Entity<Query<(), ClaudeProbe>>,
    catalog: Entity<Query<(), OpencodeCatalog>>,
}

fn save(settings: &Entity<Settings>, patch: impl Fn(&mut AppSettings) + 'static, cx: &mut App) {
    settings.update(cx, |s, cx| s.save(patch, cx));
}

fn default_harness(s: &AppSettings) -> &str {
    s.providers.default_harness.as_deref().unwrap_or("claude")
}

impl General {
    pub fn new(ctx: &Ctx, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        Self {
            ctx: ctx.clone(),
            hyprlayer: cx.new(|cx| HyprlayerCard::new(ctx, cx)),
            probe: models::claude_probe(ctx, cx),
            catalog: models::opencode_catalog(ctx, cx),
        }
    }

    fn title_choices(&self, s: &AppSettings, cx: &App) -> Vec<ui::Choice> {
        models::title_model_choices(
            self.probe.read(cx).last(),
            self.catalog.read(cx).last(),
            s,
            s.tab_titles.model.as_deref(),
        )
    }
}

impl Render for General {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.ctx.settings.read(cx).view();
        let error = self.ctx.settings.read(cx).error.clone();
        let loaded = view.is_some();
        let s = view.unwrap_or_default();
        let settings = &self.ctx.settings;

        let harness = default_harness(&s).to_string();
        let harness_picker = {
            let (settings, current) = (settings.clone(), harness.clone());
            ui::segmented(
                "settings:general:default-harness",
                &HARNESSES,
                &harness,
                pick(move |v, _, cx| {
                    if loaded && v != current {
                        let v = v.to_string();
                        save(
                            &settings,
                            move |a| a.providers.default_harness = Some(v.clone()),
                            cx,
                        );
                    }
                }),
                cx,
            )
        };

        let titles_on = s.tab_titles.enabled;
        let titles_switch = {
            let settings = settings.clone();
            ui::switch(
                "settings:general:tab-titles",
                titles_on,
                !loaded,
                click(move |_, cx| save(&settings, move |a| a.tab_titles.enabled = !titles_on, cx)),
                cx,
            )
        };
        let pinned = s.tab_titles.model.clone();
        let title_value = models::title_model_value(pinned.as_deref()).to_string();
        let title_model = {
            let settings = settings.clone();
            ui::select(
                "settings:general:title-model",
                &title_value,
                self.title_choices(&s, cx),
                !loaded || !titles_on,
                &self.ctx.menus,
                pick(move |v, _, cx| {
                    let next = models::title_model_from_value(v);
                    if next != pinned {
                        save(&settings, move |a| a.tab_titles.model = next.clone(), cx);
                    }
                }),
                cx,
            )
        };
        let title_copy = if harness == "codex" {
            "Defaults to GPT-5.4-Mini, matching your default harness. Pick a model to pin it."
        } else {
            "Defaults to Claude Haiku, and follows your default harness. Pick a model to pin it."
        };

        let recaps_on = s.recaps.enabled;
        let recaps = {
            let settings = settings.clone();
            ui::switch(
                "settings:general:recaps",
                recaps_on,
                !loaded,
                click(move |_, cx| save(&settings, move |a| a.recaps.enabled = !recaps_on, cx)),
                cx,
            )
        };

        let confirm = s.quit.confirm;
        let quit = {
            let settings = settings.clone();
            ui::switch(
                "settings:general:confirm-quit",
                confirm,
                !loaded,
                click(move |_, cx| save(&settings, move |a| a.quit.confirm = !confirm, cx)),
                cx,
            )
        };
        let quit_copy = if cfg!(target_os = "macos") {
            "Ask before ⌘Q or closing the window quits. Agents, terminals, and scripts keep running on the server."
        } else {
            "Ask before closing the window quits. Agents, terminals, and scripts keep running on the server."
        };

        // G13: the Updates card (not on macOS).
        div()
            .flex()
            .flex_col()
            .gap(zpx(14.0))
            .when_some(error, |el, e| el.child(ui::note(e.message, true, cx)))
            .child(self.hyprlayer.clone())
            .child(
                ui::card(cx)
                    .child(ui::card_title("Default harness", cx))
                    .child(ui::copy(
                        "The harness new chats and the Commit & Ship actions start on. Set each harness's model on its own tab under Harnesses.",
                        cx,
                    ))
                    .child(div().flex().child(harness_picker)),
            )
            .child(
                ui::card(cx)
                    .gap(zpx(0.0))
                    .child(ui::card_title("Tab titles", cx))
                    .child(ui::copy(
                        "Names each agent tab from its first prompt. Manual renames stick.",
                        cx,
                    ))
                    .child(ui::row(
                        "Auto-generate tab titles",
                        Some("Off keeps the default “Agent N” name."),
                        titles_switch,
                        cx,
                    ))
                    .child(ui::row("Title model", Some(title_copy), title_model, cx)),
            )
            .child(
                ui::card(cx)
                    .gap(zpx(0.0))
                    .child(ui::card_title("Recaps", cx))
                    .child(ui::row(
                        "Recap turns that finish while you're away",
                        Some("Uses the title model."),
                        recaps,
                        cx,
                    )),
            )
            // G11h: the Browser card.
            .child(
                ui::card(cx)
                    .gap(zpx(0.0))
                    .child(ui::card_title("Quitting", cx))
                    .child(ui::row("Confirm before quitting", Some(quit_copy), quit, cx)),
            )
        // G11f: the Setup wizard card's "Re-run setup".
    }
}

impl Tab for General {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let view = store.view();
        json!({
            "loaded": view.is_some(),
            "defaultHarness": view.as_ref().map(default_harness),
            "tabTitles": view.as_ref().map(|s| &s.tab_titles),
            "titleModelChoices": view
                .as_ref()
                .map(|s| self.title_choices(s, cx).into_iter().map(|c| c.value).collect::<Vec<_>>()),
            "recaps": view.as_ref().map(|s| s.recaps.enabled),
            "confirmQuit": view.as_ref().map(|s| s.quit.confirm),
            "error": store.error.as_ref().map(|e| &e.message),
            "hyprlayer": self.hyprlayer.read(cx).dump(cx),
        })
    }
}
