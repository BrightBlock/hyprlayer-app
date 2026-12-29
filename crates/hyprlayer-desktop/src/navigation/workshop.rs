//! The shell's side of the Workshop route and the prompt palette overlay.

use gpui::{App, AppContext as _, Context, Entity, Subscription, Window, actions};
use serde_json::Value;

use super::{Navigation, Overlay, Route};
use crate::features::prompts::{BuiltinId, PaletteEvent, PromptContext, PromptPalette};
use crate::features::session::model::SessionModel;
use crate::features::session::tab::SessionTab;
use crate::features::workshop::{Section, WorkshopPage};
use crate::keymap::{PromptsPalette, WsCommit, WsShip};
use crate::tabs::kinds::TabPlace;
use crate::tabs::tree::SESSION;

// `⌘,` opens quick settings, so a Workshop view's Settings link asks for the page itself.
actions!(hyprlayer, [OpenSettingsPage]);

impl Navigation {
    /// What the Settings nav's Workshop link, the bundle card's Manage and the palette open.
    pub fn open_workshop(
        &mut self,
        section: Section,
        project: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let page = self.workshop_page(cx);
        page.update(cx, |p, cx| p.show(section, project, cx));
        // `go` leaves the overlays alone when the route is already the Workshop.
        self.set_overlay(None);
        self.status_open = false;
        crate::features::session_extras::sessions::close(cx);
        self.go(Route::Workshop, cx);
        cx.notify();
    }

    pub(super) fn workshop_page(&mut self, cx: &mut Context<Self>) -> Entity<WorkshopPage> {
        let visible = self.route == Route::Workshop;
        self.workshop
            .get_or_insert_with(|| {
                cx.new(|cx| WorkshopPage::new(self.services.clone(), visible, cx))
            })
            .clone()
    }

    /// An open tab's model of `session`, once its first read landed.
    pub fn session_model(&self, session: &str, cx: &App) -> Option<Entity<SessionModel>> {
        self.views
            .values()
            .filter_map(SessionTab::of)
            .find_map(|tab| {
                let model = tab.read(cx).model()?;
                let m = model.read(cx);
                (m.id() == session && m.entry().is_some()).then(|| model.clone())
            })
    }

    /// `bindSessionToShell` while `place` is still an unstarted agent tab, else `openPromptTab`.
    /// A session tab binds itself only from its own composer, so the tab's view is rebuilt.
    pub fn bind_session_tab(
        &mut self,
        place: &TabPlace,
        session: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        let unstarted = (self.state.tabs.get(&place.workstream))
            .and_then(|t| t.tabs.iter().find(|t| t.id == place.tab))
            .filter(|t| t.spec.kind == SESSION && t.spec.key.is_none())
            .cloned();
        let Some(tab) = unstarted else {
            return self.select_agent_tab(&place.workstream, session, title, cx);
        };
        self.drop_view(&place.workstream, tab, cx);
        let bound = (self.state.tabs.get_mut(&place.workstream))
            .and_then(|t| t.tabs.iter_mut().find(|t| t.id == place.tab));
        if let Some(tab) = bound {
            tab.spec.key = Some(session.to_string());
            tab.spec.title = title.to_string();
            tab.spec.untitled = false;
        }
        // The rebuilt tab opens its model once the row is listed.
        self.sessions.update(cx, |q, cx| q.invalidate(cx));
        self.save();
        cx.notify();
    }

    /// The focused pane's active tab, where a prompt run sends.
    fn focused_place(&self, cx: &gpui::App) -> Option<TabPlace> {
        let (workstream, tabs) = self.current_tabs()?;
        let tab = tabs.active_tab()?;
        Some(TabPlace {
            workstream: workstream.to_string(),
            project: self.workstream(workstream, cx)?.item.project_path,
            tab: tab.id,
            spec: tab.spec.clone(),
        })
    }

    /// The shown workstream and its focused tab: where a prompt runs.
    pub fn prompt_context(&self, cx: &gpui::App) -> PromptContext {
        PromptContext {
            workstream: self.route.item().and_then(|id| self.workstream(id, cx)),
            tab: self.focused_place(cx),
        }
    }

    /// A custom prompt's own chord runs it, once per press (`usePromptHotkeys`' `e.repeat`);
    /// keystrokes reach this after every binding had its turn.
    pub(super) fn watch_prompt_chords(cx: &mut Context<Self>) -> Subscription {
        cx.observe_keystrokes(|this, event, window, cx| {
            if !std::mem::take(&mut this.key_held) && !this.in_practice(cx) {
                this.on_prompt_chord(event, window, cx)
            }
        })
    }

    pub(super) fn on_prompts(
        &mut self,
        _: &PromptsPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.overlay, Some(Overlay::Prompts(..))) {
            self.close_overlay(window, cx);
            return;
        }
        let context = self.prompt_context(cx);
        let services = self.services.clone();
        let palette = cx.new(|cx| PromptPalette::new(services, context, window, cx));
        let events = cx.subscribe_in(&palette, window, |this, palette, event, window, cx| {
            let context = palette.read(cx).context.clone();
            match event {
                PaletteEvent::Close => this.close_overlay(window, cx),
                PaletteEvent::ManagePrompts => {
                    // The palette's field held focus; the shell takes it back before it goes.
                    this.close_overlay(window, cx);
                    this.open_workshop(Section::Prompts, None, cx);
                }
                PaletteEvent::Run(id) => {
                    this.close_overlay(window, cx);
                    this.run_prompt(id, &context, window, cx);
                }
                PaletteEvent::Builtin(id) => {
                    this.close_overlay(window, cx);
                    match id {
                        BuiltinId::Commit => window.dispatch_action(Box::new(WsCommit), cx),
                        BuiltinId::Ship => window.dispatch_action(Box::new(WsShip), cx),
                    }
                }
            }
        });
        self.status_open = false;
        crate::features::session_extras::sessions::close(cx);
        self.set_overlay(Some(Overlay::Prompts(palette, events)));
        cx.notify();
    }

    pub(super) fn route_dump(&self, cx: &gpui::App) -> Value {
        let mut route = self.route.dump();
        if let (Route::Workshop, Some(page)) = (&self.route, &self.workshop) {
            let page = page.read(cx);
            route["section"] = page.section().key().into();
            route["project"] = page.project().into();
        }
        route
    }
}
