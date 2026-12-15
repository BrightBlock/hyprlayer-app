//! About (`AboutSettings.tsx`): this version's notes, Updates and the release channel, the
//! Hyprlayer CLI and agent bundle, and the logs.

use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Window, div,
};
use hyprlayer_models::ReleaseNotes;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::bundle::HyprlayerCard;
use super::ui::{self, click};
use super::updates;
use super::{Ctx, Section, Tab};
use crate::features::tour::Tour;
use crate::navigation::Route;

pub struct About {
    ctx: Ctx,
    hyprlayer: Entity<HyprlayerCard>,
    /// Whether this visit shows the release notes, decided when it starts; `None` between visits.
    notes_shown: Option<bool>,
}

impl About {
    pub fn new(ctx: &Ctx, _window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        Self {
            ctx: ctx.clone(),
            hyprlayer: cx.new(|cx| HyprlayerCard::new(ctx, cx)),
            notes_shown: None,
        }
    }

    fn on_page(&self, cx: &App) -> bool {
        let settings = self
            .ctx
            .nav
            .upgrade()
            .is_some_and(|n| n.read(cx).route == Route::Settings);
        let section = self.ctx.page.upgrade().map(|p| p.read(cx).section);
        settings && section == Some(Section::About)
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
}

impl Render for About {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let notes = self.visit_notes(cx);
        div()
            .flex()
            .flex_col()
            .gap(zpx(14.0))
            .children(notes.map(|e| notes_card(&e, cx)))
            .child(updates::card(&self.ctx.updates, &self.ctx.menus, cx))
            .child(self.hyprlayer.clone())
            .child(logs_card(cx))
    }
}

/// `UpdatesCard` with nothing pending: where the release notes card's See all changes lands.
fn notes_card(entry: &ReleaseNotes, cx: &App) -> impl IntoElement + use<> {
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
            .children(entry.groups().into_iter().map(|(title, notes)| {
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .children(title.map(|title| {
                        div()
                            .pt(zpx(6.0))
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child(title)
                    }))
                    .children(notes.iter().map(|note| {
                        div()
                            .flex()
                            .gap(zpx(8.0))
                            .typed(Type::Body)
                            .text_color(t.ink_dim)
                            .child(div().flex_none().child("•"))
                            .child(div().min_w_0().child(note.clone()))
                    }))
            })),
    )
}

fn logs_card(cx: &App) -> impl IntoElement {
    ui::card(cx)
        .child(ui::card_head(
            "Logs and diagnostics",
            Some("Diagnostics hide your home folder's path."),
            cx,
        ))
        .child(ui::row(
            "Logs",
            None,
            div()
                .flex()
                .gap(zpx(8.0))
                .child(ui::button(
                    "settings:about:reveal-logs",
                    "Reveal logs",
                    false,
                    click(|_, cx| crate::features::system::reveal_logs(cx)),
                    cx,
                ))
                .child(ui::button(
                    "settings:about:copy-diagnostics",
                    "Copy diagnostics",
                    false,
                    click(|_, cx| crate::features::system::copy_diagnostics(cx)),
                    cx,
                )),
            cx,
        ))
}

impl Tab for About {
    fn dump(&self, cx: &App) -> Value {
        json!({
            "hyprlayer": self.hyprlayer.read(cx).dump(cx),
            "updates": updates::dump(self.ctx.updates.read(cx)),
            "releaseNotes": self.notes_shown.filter(|shown| *shown).and(self.release_notes(cx)).map(|e| json!({
                "version": e.version,
                "notes": e.all_notes().len(),
                "groups": e.groups().iter().map(|(title, notes)| json!({ "title": title, "notes": notes.len() })).collect::<Vec<_>>(),
            })),
        })
    }
}
