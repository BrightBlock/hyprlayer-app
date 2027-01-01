//! The shell's side of the Workshop route and the prompt palette overlay.

use std::path::Path;

use gpui::{App, AppContext as _, Context, Entity, Subscription, Window, actions};
use hyprlayer_core::agents::overlay_lookup_keys;
use serde_json::Value;

use super::toast::{Toast, Tone};
use super::{Navigation, Overlay, Route};
use crate::features::agents::{AgentTab, is_system};
use crate::features::prompts::{BuiltinId, PaletteEvent, PromptContext, PromptPalette};
use crate::features::session::model::SessionModel;
use crate::features::session::tab::SessionTab;
use crate::features::workshop::{Section, WorkshopEvent, WorkshopPage, WorkshopRequest};
use crate::keymap::{PromptsPalette, WsCommit, WsShip};
use crate::tabs::kinds::TabPlace;
use crate::tabs::tree::{SESSION, SeedAgent, TabSpec};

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

    pub fn open_workshop_agent(
        &mut self,
        key: String,
        name: String,
        project: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.connection.read(cx).client() else {
            self.show_toast(
                Toast::new(
                    format!("The agent \"{name}\" no longer exists."),
                    Tone::Warn,
                ),
                cx,
            );
            return;
        };
        let lookup_project = project.clone();
        let reply = self
            .io
            .spawn(async move { client.list_agent_files(lookup_project).await });
        cx.spawn_in(window, async move |this, cx| {
            let agents = reply.await.ok().and_then(Result::ok).unwrap_or_default();
            let _ = this.update_in(cx, |this, window, cx| {
                let project_root = project.as_deref().map(Path::new);
                let found = agents.iter().find(|a| {
                    overlay_lookup_keys(a, project_root)
                        .iter()
                        .any(|k| k == &key)
                });
                let Some(agent) = found else {
                    this.show_toast(
                        Toast::new(
                            format!("The agent \"{name}\" no longer exists."),
                            Tone::Warn,
                        ),
                        cx,
                    );
                    return;
                };
                let tab = if is_system(agent) {
                    AgentTab::System
                } else {
                    AgentTab::Yours
                };
                let section = match tab {
                    AgentTab::Yours => Section::Agents,
                    AgentTab::System => Section::System,
                };
                let scope_project = (agent.source == "project").then_some(project).flatten();
                this.open_workshop(section, scope_project, cx);
                let path = agent.path.clone();
                let page = this.workshop_page(cx);
                page.update(cx, |p, cx| {
                    p.request(WorkshopRequest::OpenAgent { path, tab }, window, cx)
                });
            });
        })
        .detach();
    }

    pub fn start_chat_as_agent(
        &mut self,
        key: String,
        name: String,
        project: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(workstreams) = self.workstreams.read(cx).last() else {
            self.show_toast(
                Toast::new("Create a workstream first to start a chat.", Tone::Warn),
                cx,
            );
            return;
        };
        let is_eligible = |id: &str| {
            workstreams.iter().find(|w| w.item.id == id).filter(|w| {
                !self.is_lead_workstream(&w.item.id, cx)
                    && project.as_deref().is_none_or(|p| w.item.project_path == p)
            })
        };
        let from_back = self
            .back
            .iter()
            .rev()
            .find_map(|r| r.item().and_then(is_eligible));
        let target = from_back
            .or_else(|| {
                workstreams.iter().find(|w| {
                    !self.is_lead_workstream(&w.item.id, cx)
                        && project.as_deref().is_none_or(|p| w.item.project_path == p)
                })
            })
            .cloned();
        let Some(ws) = target else {
            self.show_toast(
                Toast::new("Create a workstream first to start a chat.", Tone::Warn),
                cx,
            );
            return;
        };
        let title = self.tabs(&ws.item.id).new_agent_title();
        let mut spec = TabSpec::agent(title);
        spec.seed_agent = Some(SeedAgent { key, name });
        spec.default_agent_dismissed = true;
        self.tabs_to_open(&ws.item.id, cx).append(spec);
        self.tabs_rev += 1;
        self.save();
        self.go_page(Route::workstream(&ws.item.project_path, &ws.item.id), cx);
        cx.notify();
    }

    pub(super) fn workshop_page(&mut self, cx: &mut Context<Self>) -> Entity<WorkshopPage> {
        let visible = self.route == Route::Workshop;
        if let Some(page) = &self.workshop {
            return page.clone();
        }
        let page = cx.new(|cx| WorkshopPage::new(self.services.clone(), visible, cx));
        self.workshop_sub =
            Some(
                cx.subscribe(&page, |this, _, event: &WorkshopEvent, cx| match event {
                    WorkshopEvent::StartChat { key, name, project } => {
                        this.start_chat_as_agent(key.clone(), name.clone(), project.clone(), cx)
                    }
                }),
            );
        self.workshop = Some(page.clone());
        page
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
