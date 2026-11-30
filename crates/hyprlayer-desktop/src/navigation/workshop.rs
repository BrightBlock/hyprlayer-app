//! The shell's side of the Workshop route and the prompt palette overlay.

use gpui::{AppContext as _, Context, Entity, Window};
use serde_json::Value;

use super::{Navigation, Overlay, Route};
use crate::features::prompts::{PaletteEvent, PromptContext, PromptPalette};
use crate::features::workshop::{Section, WorkshopPage};
use crate::keymap::PromptsPalette;
use crate::tabs::kinds::TabPlace;

impl Navigation {
    /// What the settings popover's Workshop row and the bundle's Manage open.
    pub fn open_workshop(
        &mut self,
        section: Section,
        project: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let page = self.workshop_page(cx);
        page.update(cx, |p, cx| p.show(section, project, cx));
        // `go` leaves the overlays alone when the route is already the Workshop.
        self.overlay = None;
        self.status_open = false;
        self.sessions_open = false;
        self.go(Route::Workshop, cx);
        cx.notify();
    }

    pub(super) fn workshop_page(&mut self, cx: &mut Context<Self>) -> Entity<WorkshopPage> {
        if let Some(page) = &self.workshop {
            return page.clone();
        }
        let services = self.services.clone();
        let page = cx.new(|cx| WorkshopPage::new(services, cx));
        self.workshop = Some(page.clone());
        page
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
        let context = PromptContext {
            workstream: self.route.item().and_then(|id| self.workstream(id, cx)),
            tab: self.focused_place(cx),
        };
        let services = self.services.clone();
        let palette = cx.new(|cx| PromptPalette::new(services, context, window, cx));
        let events = cx.subscribe_in(&palette, window, |this, _, event, window, cx| match event {
            PaletteEvent::Close => this.close_overlay(window, cx),
            PaletteEvent::ManagePrompts => this.open_workshop(Section::Prompts, None, cx),
        });
        self.status_open = false;
        self.sessions_open = false;
        self.overlay = Some(Overlay::Prompts(palette, events));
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
