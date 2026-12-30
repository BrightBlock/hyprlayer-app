//! General (`GeneralSettings.tsx`): the default harness, tab titles, recaps, the browser, quitting
//! and the setup wizard.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_ui::brand::mark;
use hyprlayer_ui::icon::Size;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::models;
use super::ui::{self, click, pick};
use super::{Ctx, Tab, default_harnesses};
use crate::error::UiError;
use crate::navigation::NavEvent;
use crate::query::Query;
use crate::settings_store::Settings;

const BROWSER: &str = "settings:general:browser";

pub struct General {
    ctx: Ctx,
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
        if let Some(nav) = ctx.nav.upgrade() {
            cx.observe(&nav, |_, _, cx| cx.notify()).detach();
        }
        Self {
            ctx: ctx.clone(),
            probe: crate::catalog::claude_probe(&ctx.connection, &ctx.io, cx),
            catalog: crate::catalog::opencode_catalog(&ctx.connection, &ctx.io, cx),
        }
    }

    fn browser(&self, cx: &App) -> Option<String> {
        self.ctx
            .nav
            .upgrade()
            .and_then(|nav| nav.read(cx).browser())
    }

    fn browser_error(&self, cx: &App) -> Option<UiError> {
        self.ctx
            .nav
            .upgrade()
            .and_then(|nav| nav.read(cx).browsers().err().cloned())
    }

    /// `BrowserCard`'s options: System default, then each browser that names its app.
    fn browser_choices(&self, cx: &App) -> Vec<ui::Choice> {
        let detected = self
            .ctx
            .nav
            .upgrade()
            .and_then(|nav| nav.read(cx).browsers().ok().map(<[_]>::to_vec))
            .unwrap_or_default();
        std::iter::once(ui::Choice::new("", "System default"))
            .chain(
                detected
                    .into_iter()
                    .filter_map(|t| Some(ui::Choice::new(t.open_with?, t.name))),
            )
            .collect()
    }

    fn browser_label(&self, choices: &[ui::Choice], cx: &App) -> String {
        let value = self.browser(cx).unwrap_or_default();
        let detecting = self
            .ctx
            .nav
            .upgrade()
            .is_some_and(|nav| nav.read(cx).detecting_browsers());
        choices
            .iter()
            .find(|c| c.value == value)
            .map(|c| c.label.clone())
            .unwrap_or_else(|| {
                if detecting {
                    hyprlayer_client::editors::browser_name(&value)
                } else {
                    hyprlayer_client::editors::browser_label(&value)
                }
            })
    }

    fn title_choices(&self, s: &AppSettings, cx: &App) -> Vec<ui::Choice> {
        models::title_model_choices(
            self.probe.read(cx).last(),
            self.catalog.read(cx).last(),
            s,
            s.tab_titles.model.as_deref(),
            self.ctx.connection.read(cx).antigravity_supported(),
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
        let nav = self.ctx.nav.clone();

        let harness = default_harness(&s).to_string();
        let antigravity_supported = self.ctx.connection.read(cx).antigravity_supported();
        let harness_picker = {
            let (settings, current) = (settings.clone(), harness.clone());
            harness_picker(
                &harness,
                antigravity_supported,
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
        let browser = {
            let nav = self.ctx.nav.clone();
            let value = self.browser(cx).unwrap_or_default();
            let choices = self.browser_choices(cx);
            let label = self.browser_label(&choices, cx);
            ui::select_as(
                BROWSER,
                &value,
                label,
                choices,
                false,
                &self.ctx.menus,
                pick(move |v, _, cx| {
                    let next = (!v.is_empty()).then(|| v.to_string());
                    if let Some(nav) = nav.upgrade() {
                        nav.update(cx, |n, cx| n.set_browser(next, cx));
                    }
                }),
                cx,
            )
            .w(zpx(220.0))
        };

        div()
            .flex()
            .flex_col()
            .gap(zpx(14.0))
            .when_some(error, |el, e| el.child(ui::note(e.message, true, cx)))
            .child(
                ui::card(cx)
                    .child(ui::card_head(
                        "Default harness",
                        Some("New chats and Commit & Ship start here."),
                        cx,
                    ))
                    .child(harness_picker),
            )
            .child(
                ui::card(cx)
                    .child(ui::card_head(
                        "Tab titles and recaps",
                        Some("Names each tab from its first prompt."),
                        cx,
                    ))
                    .child(ui::divided(
                        [
                            ui::row("Auto-generate tab titles", None, titles_switch, cx)
                                .into_any_element(),
                            ui::row(
                                "Summaries model",
                                Some("Names tabs and writes recaps."),
                                title_model.w(zpx(190.0)),
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Recap turns that finish while you're away",
                                None,
                                recaps,
                                cx,
                            )
                            .into_any_element(),
                        ],
                        tokens(cx).edge_2,
                    )),
            )
            .child(
                ui::card(cx)
                    .when_some(self.browser_error(cx), |el, e| {
                        el.child(
                            ui::error_note(&format!("{BROWSER}:error"), &e, None, cx).mb(zpx(12.0)),
                        )
                    })
                    .child(ui::rows(
                        [
                            ui::row("Browser", Some("Where links open."), browser, cx)
                                .into_any_element(),
                            ui::row(
                                "Confirm before quitting",
                                Some("Agents keep running on the server."),
                                quit,
                                cx,
                            )
                            .into_any_element(),
                        ],
                        cx,
                    )),
            )
            .child(
                ui::card(cx)
                    .child(ui::card_head(
                        "Setup wizard",
                        Some("Repair agent links or change your thoughts repo."),
                        cx,
                    ))
                    .child(div().flex().child(ui::button(
                        "settings:general:rerun-setup",
                        "Re-run setup",
                        false,
                        click(move |_, cx| {
                            let _ = nav.update(cx, |_, cx| {
                                cx.emit(NavEvent::OpenSetup(
                                    hyprlayer_client::setup::SetupStart::Rerun,
                                ))
                            });
                        }),
                        cx,
                    ))),
            )
    }
}

/// `HarnessPicker`'s radio row: four bordered tiles, each `settings:general:default-harness:<key>`.
fn harness_picker(
    value: &str,
    antigravity_supported: bool,
    on: ui::Pick,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .flex()
        .gap(zpx(8.0))
        .children(
            default_harnesses(antigravity_supported).map(|(key, label)| {
                let selected = key == value;
                let (on, key) = (on.clone(), key.to_string());
                let id: SharedString = format!("settings:general:default-harness:{key}").into();
                tracked(
                    id.clone(),
                    div()
                        .id(ElementId::Name(id))
                        .relative()
                        .flex_grow(1.0)
                        .min_w_0()
                        .h(zpx(38.0))
                        .px(zpx(8.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(zpx(6.0))
                        .rounded(zpx(3.0))
                        .border_1()
                        .typed(Type::Body)
                        .cursor_pointer()
                        .map(|el| {
                            if selected {
                                el.border_color(t.accent)
                                    .bg(t.panel_2)
                                    .text_color(t.ink)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                            } else {
                                el.border_color(t.edge)
                                    .bg(t.panel)
                                    .text_color(t.ink_2)
                                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                            }
                        })
                        .child(mark(crate::format::harness_brand(&key), Size::Md))
                        .child(div().truncate().child(label))
                        .on_click(move |_, window, cx| on(&key, window, cx)),
                )
            }),
        )
}

impl Tab for General {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let view = store.view();
        let choices = self.browser_choices(cx);
        let browser_label = self.browser_label(&choices, cx);
        json!({
            "loaded": view.is_some(),
            "defaultHarness": view.as_ref().map(default_harness),
            "tabTitles": view.as_ref().map(|s| &s.tab_titles),
            "titleModelChoices": view
                .as_ref()
                .map(|s| self.title_choices(s, cx).into_iter().map(|c| c.value).collect::<Vec<_>>()),
            "recaps": view.as_ref().map(|s| s.recaps.enabled),
            "confirmQuit": view.as_ref().map(|s| s.quit.confirm),
            "browser": self.browser(cx),
            "browserLabel": browser_label,
            "browsers": choices.into_iter().map(|c| json!({ "value": c.value, "label": c.label })).collect::<Vec<_>>(),
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}
