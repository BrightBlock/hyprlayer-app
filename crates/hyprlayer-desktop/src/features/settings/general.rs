//! General (`GeneralSettings.tsx`): this version's notes, Updates, the Hyprlayer card, the default
//! harness, tab titles, recaps, quitting and the setup wizard.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    Window,
};
use hyprlayer_client::editors::{self, EditorTarget};
use hyprlayer_client::error::AppError;
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::ReleaseNotes;
use hyprlayer_ui::brand::{mark, Brand};
use hyprlayer_ui::icon::Size;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::bundle::HyprlayerCard;
use super::models;
use super::store::Settings;
use super::ui::{self, click, pick};
use super::updates;
use super::{Ctx, Section, Tab, DEFAULT_HARNESSES};
use crate::config::Editors;
use crate::error::UiError;
use crate::features::tour::Tour;
use crate::navigation::{NavEvent, Route};
use crate::query::Query;

const BROWSER: &str = "settings:general:browser";

pub struct General {
    ctx: Ctx,
    hyprlayer: Entity<HyprlayerCard>,
    probe: Entity<Query<(), ClaudeProbe>>,
    catalog: Entity<Query<(), OpencodeCatalog>>,
    /// `useBrowserTargets`: this machine's browsers, detected once per page.
    browsers: Result<Vec<EditorTarget>, UiError>,
    /// Whether this visit shows the release notes, decided when it starts; `None` between visits.
    notes_shown: Option<bool>,
    _detect: Option<Task<()>>,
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
        cx.observe(&ctx.updates, |_, _, cx| cx.notify()).detach();
        if let Some(nav) = ctx.nav.upgrade() {
            cx.observe(&nav, |this, _, cx| {
                this.end_visit(cx);
                cx.notify();
            })
            .detach();
        }
        if let Some(page) = ctx.page.upgrade() {
            cx.observe(&page, |this, _, cx| this.end_visit(cx)).detach();
        }
        let (browsers, detect) = match &ctx.connection.read(cx).config().browsers {
            Editors::Fixed(list) => (list.clone(), None),
            Editors::Detect => {
                let found = ctx
                    .io
                    .spawn(async { tokio::task::spawn_blocking(editors::detect_browsers).await });
                let task = cx.spawn(async move |this, cx| {
                    let found = match found.await {
                        Ok(Ok(found)) => Ok(found),
                        failed => Err(UiError::from(AppError::internal(format!(
                            "browser detection failed: {failed:?}"
                        )))),
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.browsers = found;
                        cx.notify();
                    });
                });
                (Vec::new(), Some(task))
            }
        };
        Self {
            ctx: ctx.clone(),
            hyprlayer: cx.new(|cx| HyprlayerCard::new(ctx, cx)),
            probe: crate::catalog::claude_probe(&ctx.connection, &ctx.io, cx),
            catalog: crate::catalog::opencode_catalog(&ctx.connection, &ctx.io, cx),
            browsers: Ok(browsers),
            notes_shown: None,
            _detect: detect,
        }
    }

    fn on_page(&self, cx: &App) -> bool {
        let settings = self
            .ctx
            .nav
            .upgrade()
            .is_some_and(|n| n.read(cx).route == Route::Settings);
        let section = self.ctx.page.upgrade().map(|p| p.read(cx).section);
        settings && section == Some(Section::General)
    }

    fn end_visit(&mut self, cx: &App) {
        if !self.on_page(cx) {
            self.notes_shown = None;
        }
    }

    fn tour(&self, cx: &App) -> Option<Entity<Tour>> {
        self.ctx.nav.upgrade()?.read(cx).tour.clone()?.upgrade()
    }

    /// This build's notes, unless the What's new card says them.
    fn release_notes(&self, cx: &App) -> Option<ReleaseNotes> {
        let tour = self.tour(cx)?;
        let tour = tour.read(cx);
        tour.release_notes()
            .filter(|_| !tour.release_notes_card_says_it())
            .cloned()
    }

    /// Kept for the whole visit, so counting the notes as seen hides them only on the next one.
    fn visit_notes(&mut self, cx: &mut Context<Self>) -> Option<ReleaseNotes> {
        let tour = self.tour(cx)?;
        let entry = self.release_notes(cx)?;
        if self.notes_shown.is_none() {
            self.notes_shown = Some(tour.read(cx).release_notes_in_settings(&entry));
            let seen = entry.clone();
            cx.defer(move |cx| {
                tour.update(cx, |t, cx| t.release_notes_seen_in_settings(&seen, cx))
            });
        }
        self.notes_shown.filter(|shown| *shown).map(|_| entry)
    }

    fn browser(&self, cx: &App) -> Option<String> {
        self.ctx
            .nav
            .upgrade()
            .and_then(|nav| nav.read(cx).browser())
    }

    /// `BrowserCard`'s options: System default, then each browser that names its app.
    fn browser_choices(&self) -> Vec<ui::Choice> {
        let detected = self.browsers.as_deref().unwrap_or_default();
        std::iter::once(ui::Choice::new("", "System default"))
            .chain(
                detected
                    .iter()
                    .filter_map(|t| Some(ui::Choice::new(t.open_with.clone()?, t.name.clone()))),
            )
            .collect()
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
        let notes = self.visit_notes(cx);
        let view = self.ctx.settings.read(cx).view();
        let error = self.ctx.settings.read(cx).error.clone();
        let loaded = view.is_some();
        let s = view.unwrap_or_default();
        let settings = &self.ctx.settings;
        let nav = self.ctx.nav.clone();

        let harness = default_harness(&s).to_string();
        let harness_picker = {
            let (settings, current) = (settings.clone(), harness.clone());
            harness_picker(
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

        let browser = {
            let nav = self.ctx.nav.clone();
            ui::select(
                BROWSER,
                &self.browser(cx).unwrap_or_default(),
                self.browser_choices(),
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
            .children(notes.map(|e| notes_card(&e, cx)))
            .child(updates::card(&self.ctx.updates, &self.ctx.menus, cx))
            .child(self.hyprlayer.clone())
            .child(
                ui::card(cx)
                    .child(ui::card_head(
                        "Default harness",
                        Some("The harness new chats and the Commit & Ship actions start on. Set each harness's model on its own tab under Harnesses."),
                        cx,
                    ))
                    .child(harness_picker),
            )
            .child(
                ui::card(cx)
                    .child(ui::card_head(
                        "Tab titles",
                        Some("Names each agent tab from its first prompt. Manual renames stick."),
                        cx,
                    ))
                    .child(ui::divided(
                        [
                            ui::row(
                                "Auto-generate tab titles",
                                Some("Off keeps the default “Agent N” name."),
                                titles_switch,
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Title model",
                                Some(title_copy),
                                title_model.w(zpx(190.0)),
                                cx,
                            )
                            .into_any_element(),
                        ],
                        tokens(cx).edge_2,
                    )),
            )
            .child(
                ui::card(cx)
                    .child(ui::card_head("Recaps", None, cx))
                    .child(ui::row(
                        "Recap turns that finish while you're away",
                        Some("Uses the title model."),
                        recaps,
                        cx,
                    )),
            )
            .child(
                ui::card(cx)
                    .child(ui::card_head(
                        "Browser",
                        Some("Links, and a web preview's Open in browser, open here."),
                        cx,
                    ))
                    .when_some(self.browsers.as_ref().err(), |el, e| {
                        el.child(ui::error_note(&format!("{BROWSER}:error"), e, None, cx).mb(zpx(12.0)))
                    })
                    .child(browser),
            )
            .child(
                ui::card(cx)
                    .child(ui::card_head("Quitting", None, cx))
                    .child(ui::row("Confirm before quitting", Some(quit_copy), quit, cx)),
            )
            .child(
                ui::card(cx)
                    .child(ui::card_head(
                        "Setup wizard",
                        Some("Re-run the guided setup to repair the Claude and Codex agent links or change your thoughts repository."),
                        cx,
                    ))
                    .child(div().flex().child(ui::button(
                        "settings:general:rerun-setup",
                        "Re-run setup",
                        false,
                        click(move |_, cx| {
                            let _ = nav.update(cx, |_, cx| cx.emit(NavEvent::OpenSetup));
                        }),
                        cx,
                    ))),
            )
    }
}

/// `HarnessPicker`'s radio row: four bordered tiles, each `settings:general:default-harness:<key>`.
/// `UpdatesCard` with nothing pending: where the release notes card's See all changes lands.
fn notes_card(entry: &ReleaseNotes, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let summary = Some(entry.summary.as_str()).filter(|s| !s.is_empty());
    tracked(
        "settings-release-notes",
        ui::card(cx)
            .child(ui::card_head(
                format!("What’s new in v{}", entry.version),
                summary,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .children(entry.notes.iter().map(|note| {
                        div()
                            .flex()
                            .gap(zpx(8.0))
                            .typed(Type::Body)
                            .text_color(t.ink_dim)
                            .child(div().flex_none().child("•"))
                            .child(div().min_w_0().child(note.clone()))
                    })),
            ),
    )
}

fn harness_picker(value: &str, on: ui::Pick, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .flex()
        .gap(zpx(8.0))
        .children(DEFAULT_HARNESSES.iter().map(|(key, label)| {
            let selected = *key == value;
            let (on, key) = (on.clone(), key.to_string());
            let id: SharedString = format!("settings:general:default-harness:{key}").into();
            tracked(
                id.clone(),
                div()
                    .id(ElementId::Name(id))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h(zpx(38.0))
                    .px(zpx(8.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(zpx(8.0))
                    .rounded(zpx(3.0))
                    .bg(t.panel)
                    .typed(Type::Body)
                    .cursor_pointer()
                    .map(|el| {
                        if selected {
                            // `border-ink` plus `ring-1 ring-inset ring-ink`.
                            el.border_2()
                                .border_color(t.ink)
                                .text_color(t.ink)
                                .font_weight(gpui::FontWeight::BOLD)
                        } else {
                            el.border_1()
                                .border_color(t.edge)
                                .text_color(t.ink_2)
                                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                        }
                    })
                    .child(mark(Brand::of_harness(&key), Size::Md))
                    .child(div().truncate().child(*label))
                    .on_click(move |_, window, cx| on(&key, window, cx)),
            )
        }))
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
            "browser": self.browser(cx),
            "browsers": self.browser_choices().into_iter().map(|c| json!({ "value": c.value, "label": c.label })).collect::<Vec<_>>(),
            "error": store.error.as_ref().map(|e| &e.message),
            "hyprlayer": self.hyprlayer.read(cx).dump(cx),
            "updates": updates::dump(self.ctx.updates.read(cx)),
            "releaseNotes": self.notes_shown.filter(|shown| *shown).and(self.release_notes(cx)).map(|e| json!({ "version": e.version, "notes": e.notes.len() })),
        })
    }
}
