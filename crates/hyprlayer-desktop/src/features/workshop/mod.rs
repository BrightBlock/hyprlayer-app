//! The Workshop page (`routes/WorkshopPage.tsx`, `components/workshop.tsx`): the section rail with
//! counts, the scope picker and the bundle footer around the agent, skill and prompt libraries.

pub mod bundle;
pub mod chrome;
pub mod skills;

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, deferred, div, px, AnyElement, App, AppContext as _, Context, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::agents::AgentFile;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::skills::SkillFile;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use self::bundle::BundleFooter;
use self::chrome::{bordered_row, NAV_WIDTH};
use self::skills::SkillLibrary;
use crate::error::UiError;
use crate::features::agents::{visible_agents, AgentLibrary, AgentTab};
use crate::features::prompts::{custom_prompts, PromptLibrary, BUILTIN_PROMPTS};
use crate::query::{fetch, Query};
use crate::services::Services;

/// `workshopSearch.ts`'s sections, in its order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Agents,
    System,
    Skills,
    Prompts,
}

impl Section {
    pub const ALL: [Section; 4] = [Self::Agents, Self::System, Self::Skills, Self::Prompts];

    pub fn key(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::System => "system",
            Self::Skills => "skills",
            Self::Prompts => "prompts",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Agents => "Your agents",
            Self::System => "System agents",
            Self::Skills => "Skills",
            Self::Prompts => "Prompts",
        }
    }

    fn icon(self) -> Key {
        match self {
            Self::Agents => Key::Layers,
            Self::System => Key::Plugin,
            Self::Skills => Key::Skill,
            Self::Prompts => Key::Prompt,
        }
    }
}

pub type AgentFiles = Entity<Query<Option<String>, Vec<AgentFile>>>;
pub type SkillFiles = Entity<Query<Option<String>, Vec<SkillFile>>>;

/// One scope's file lists, shared by the rail's counts and the sections that list them. No
/// runtime event names a change to them, so whatever writes one invalidates it.
#[derive(Clone)]
pub struct Scope {
    /// `None` is Global · all projects.
    pub project: Option<String>,
    pub agents: AgentFiles,
    pub skills: SkillFiles,
}

impl Scope {
    fn read<V: 'static>(services: &Services, project: Option<String>, cx: &mut Context<V>) -> Self {
        let agents = services.query(
            project.clone(),
            &[],
            fetch(
                |c: Arc<RpcClient>, p: Option<String>| async move { c.list_agent_files(p).await },
            ),
            cx,
        );
        let skills = services.query(
            project.clone(),
            &[],
            fetch(
                |c: Arc<RpcClient>, p: Option<String>| async move { c.list_skill_files(p).await },
            ),
            cx,
        );
        Self {
            project,
            agents,
            skills,
        }
    }
}

enum Shown {
    Agents(Entity<AgentLibrary>),
    Skills(Entity<SkillLibrary>),
    Prompts(Entity<PromptLibrary>),
}

pub struct WorkshopPage {
    services: Services,
    section: Section,
    scope: Scope,
    /// `workshopNavCollapsed`, which `view.toggleProjectSidebar` flips on this page.
    nav_collapsed: bool,
    scope_open: bool,
    agents: Option<Entity<AgentLibrary>>,
    system: Option<Entity<AgentLibrary>>,
    skills: Option<Entity<SkillLibrary>>,
    prompts: Option<Entity<PromptLibrary>>,
    footer: Option<Entity<BundleFooter>>,
    _reads: [Subscription; 2],
    _subscriptions: Vec<Subscription>,
}

fn observe_reads(scope: &Scope, cx: &mut Context<WorkshopPage>) -> [Subscription; 2] {
    [
        cx.observe(&scope.agents, |_, _, cx| cx.notify()),
        cx.observe(&scope.skills, |_, _, cx| cx.notify()),
    ]
}

/// A section's view, built the first time it shows; the page re-renders with it for its nav slots.
fn lazy<T: Render>(
    slot: &mut Option<Entity<T>>,
    subscriptions: &mut Vec<Subscription>,
    cx: &mut Context<WorkshopPage>,
    build: impl FnOnce(&mut Context<T>) -> T,
) -> Entity<T> {
    if let Some(view) = slot {
        return view.clone();
    }
    let view = cx.new(build);
    subscriptions.push(cx.observe(&view, |_, _, cx| cx.notify()));
    *slot = Some(view.clone());
    view
}

impl WorkshopPage {
    pub fn new(services: Services, cx: &mut Context<Self>) -> Self {
        let scope = Scope::read(&services, None, cx);
        let reads = observe_reads(&scope, cx);
        let settings = cx.observe(&services.settings, |this, _, cx| this.drop_gone_project(cx));
        Self {
            services,
            section: Section::default(),
            scope,
            nav_collapsed: false,
            scope_open: false,
            agents: None,
            system: None,
            skills: None,
            prompts: None,
            footer: None,
            _reads: reads,
            _subscriptions: vec![settings],
        }
    }

    pub fn section(&self) -> Section {
        self.section
    }

    pub fn project(&self) -> Option<&str> {
        self.scope.project.as_deref()
    }

    pub fn show(&mut self, section: Section, project: Option<String>, cx: &mut Context<Self>) {
        self.set_section(section, cx);
        self.set_project(project, cx);
    }

    pub fn set_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        self.scope_open = false;
        cx.notify();
    }

    pub fn set_project(&mut self, project: Option<String>, cx: &mut Context<Self>) {
        self.scope_open = false;
        cx.notify();
        if project == self.scope.project {
            return;
        }
        self.scope = Scope::read(&self.services, project, cx);
        self._reads = observe_reads(&self.scope, cx);
        let scope = self.scope.clone();
        for view in [&self.agents, &self.system].into_iter().flatten() {
            view.update(cx, |v, cx| v.set_scope(scope.clone(), cx));
        }
        if let Some(view) = &self.skills {
            view.update(cx, |v, cx| v.set_scope(scope.clone(), cx));
        }
        if let Some(view) = &self.footer {
            view.update(cx, |v, cx| v.set_scope(scope, cx));
        }
    }

    pub fn toggle_nav(&mut self, cx: &mut Context<Self>) {
        self.nav_collapsed = !self.nav_collapsed;
        cx.notify();
    }

    /// Escape closes the scope picker, as the webview's `Popover` does.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.scope_open {
            self.scope_open = false;
            cx.notify();
        }
    }

    fn projects<'a>(&self, cx: &'a App) -> Option<&'a [ProjectView]> {
        let bootstrap = self.services.settings.read(cx).bootstrap.read(cx);
        bootstrap.last().map(|b| b.projects.as_slice())
    }

    /// A scope whose project was removed falls back to Global, as an unknown `project` param does.
    fn drop_gone_project(&mut self, cx: &mut Context<Self>) {
        let gone = match (&self.scope.project, self.projects(cx)) {
            (Some(path), Some(projects)) => !projects.iter().any(|p| &p.path == path),
            _ => false,
        };
        if gone {
            self.set_project(None, cx);
        }
        cx.notify();
    }

    /// `useWorkshopChrome`'s counts; `None` until that list is read.
    fn counts(&self, cx: &App) -> [Option<usize>; 4] {
        let project_scope = self.scope.project.is_some();
        let agents = self.scope.agents.read(cx).last();
        let count = |tab| agents.map(|a| visible_agents(a, tab, project_scope, "").len());
        let prompts = self
            .services
            .settings
            .read(cx)
            .view()
            .map(|s| BUILTIN_PROMPTS.len() + custom_prompts(&s).len());
        [
            count(AgentTab::Yours),
            count(AgentTab::System),
            self.scope.skills.read(cx).last().map(Vec::len),
            prompts,
        ]
    }

    fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Shown {
        let (services, scope) = (self.services.clone(), self.scope.clone());
        let subs = &mut self._subscriptions;
        match self.section {
            Section::Agents => Shown::Agents(lazy(&mut self.agents, subs, cx, |cx| {
                AgentLibrary::new(services, scope, AgentTab::Yours, window, cx)
            })),
            Section::System => Shown::Agents(lazy(&mut self.system, subs, cx, |cx| {
                AgentLibrary::new(services, scope, AgentTab::System, window, cx)
            })),
            Section::Skills => Shown::Skills(lazy(&mut self.skills, subs, cx, |cx| {
                SkillLibrary::new(services, scope, window, cx)
            })),
            Section::Prompts => Shown::Prompts(lazy(&mut self.prompts, subs, cx, |cx| {
                PromptLibrary::new(services, window, cx)
            })),
        }
    }

    fn footer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<BundleFooter> {
        let (services, scope) = (self.services.clone(), self.scope.clone());
        lazy(&mut self.footer, &mut self._subscriptions, cx, |cx| {
            BundleFooter::new(services, scope, window, cx)
        })
    }

    fn render_section_row(
        &self,
        section: Section,
        n: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let selected = section == self.section;
        let id = format!("workshop-section:{}", section.key());
        tracked(
            id.clone(),
            bordered_row(SharedString::from(id), selected, cx)
                .px(px(10.0))
                .py(px(8.0))
                .typed(Type::Body)
                .on_click(cx.listener(move |this, _, _, cx| this.set_section(section, cx)))
                .child(
                    div()
                        .flex_none()
                        .text_color(if selected { t.accent } else { t.ink_dim })
                        .child(icon(section.icon(), Size::Md)),
                )
                .child(div().flex_1().min_w_0().truncate().child(section.label()))
                .children(n.map(|n| {
                    div()
                        .flex_none()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .opacity(0.7)
                        .child(n.to_string())
                })),
        )
        .into_any_element()
    }

    /// `WorkshopScopePicker`.
    fn render_scope(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let projects: Vec<(String, String)> = self
            .projects(cx)
            .unwrap_or_default()
            .iter()
            .map(|p| (p.path.clone(), p.mapped_name.clone()))
            .collect();
        let current = self
            .scope
            .project
            .as_ref()
            .and_then(|path| projects.iter().find(|(p, _)| p == path))
            .map(|(_, name)| name.clone());
        let mark = move |name: Option<&str>| match name {
            Some(name) => avatar(name, t).into_any_element(),
            None => div()
                .text_color(t.ink_dim)
                .child(icon(Key::Layers, Size::Sm))
                .into_any_element(),
        };
        let trigger = tracked(
            "workshop-scope",
            div()
                .id("workshop-scope")
                .relative()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .px(px(10.0))
                .py(px(6.0))
                .typed(Type::Body)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.4)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.scope_open = !this.scope_open;
                    cx.notify();
                }))
                .child(mark(current.as_deref()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(current.clone().unwrap_or_else(|| GLOBAL.into())),
                )
                .child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::ChevronDown, Size::Xs)),
                ),
        );
        let item = |key: String, project: Option<&(String, String)>, cx: &mut Context<Self>| {
            let path = project.map(|(path, _)| path.clone());
            let active = path == self.scope.project;
            let name = project.map(|(_, name)| name.as_str());
            let label = name.unwrap_or(GLOBAL).to_string();
            tracked(
                key.clone(),
                div()
                    .id(SharedString::from(key))
                    .relative()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(4.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .typed(Type::Body)
                    .cursor_pointer()
                    .map(|el| {
                        if active {
                            el.bg(t.accent.opacity(0.1)).text_color(t.ink)
                        } else {
                            el.text_color(t.ink_dim)
                                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.set_project(path.clone(), cx)))
                    .child(mark(name))
                    .child(div().flex_1().min_w_0().truncate().child(label)),
            )
            .into_any_element()
        };
        let mut items = vec![item("workshop-scope:global".into(), None, cx)];
        for p in &projects {
            items.push(item(format!("workshop-scope:{}", p.0), Some(p), cx));
        }
        // The webview's modal `Popover`: a backdrop over the window closes it, trigger included.
        let backdrop = self.scope_open.then(|| {
            let size = window.viewport_size();
            deferred(
                anchored().position(gpui::point(px(0.0), px(0.0))).child(
                    div()
                        .id("workshop-scope-backdrop")
                        .w(size.width)
                        .h(size.height)
                        .occlude()
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.dismiss(cx)),
                        ),
                ),
            )
            .with_priority(1)
        });
        let panel = self.scope_open.then(|| {
            deferred(
                anchored()
                    .snap_to_window_with_margin(px(8.0))
                    .child(tracked(
                        "workshop-scope-menu",
                        div()
                            .id("workshop-scope-menu")
                            .relative()
                            .mt(px(4.0))
                            .min_w(px(NAV_WIDTH - 24.0))
                            .max_h(px(288.0))
                            .overflow_y_scroll()
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(t.edge)
                            .bg(t.panel)
                            .p(px(4.0))
                            .shadow_md()
                            .flex()
                            .flex_col()
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .children(items),
                    )),
            )
            .with_priority(2)
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .child(trigger)
            .children(backdrop)
            .children(panel)
            .into_any_element()
    }

    /// `WorkshopNav`: the section's action and the scope picker, the rows, its filters, the footer.
    fn render_nav(
        &mut self,
        action: Option<AnyElement>,
        filters: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        // Prompts are global; the scope stays set for the other sections.
        let scope = (self.section != Section::Prompts).then(|| self.render_scope(window, cx));
        let counts = self.counts(cx);
        let rows: Vec<AnyElement> = Section::ALL
            .into_iter()
            .zip(counts)
            .map(|(section, n)| self.render_section_row(section, n, cx))
            .collect();
        let footer = self.footer(window, cx);
        tracked(
            "workshop-nav",
            div()
                .relative()
                .w(px(NAV_WIDTH))
                .flex_none()
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(t.edge)
                .bg(t.panel)
                .child(
                    div()
                        .id("workshop-nav-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(12.0))
                        .flex()
                        .flex_col()
                        .gap(px(16.0))
                        .when(action.is_some() || scope.is_some(), |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .children(action)
                                    .children(scope),
                            )
                        })
                        .child(div().flex().flex_col().gap(px(2.0)).children(rows))
                        .children(filters),
                )
                .child(
                    div()
                        .mt_auto()
                        .flex_none()
                        .border_t_1()
                        .border_color(t.edge)
                        .px(px(16.0))
                        .py(px(12.0))
                        .child(footer),
                ),
        )
        .into_any_element()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let bootstrap = self.services.settings.read(cx).bootstrap.read(cx);
        let [agents, system, skills, prompts] = self.counts(cx);
        let view = match self.section {
            Section::Agents => self.agents.as_ref().map(|v| v.read(cx).dump(cx)),
            Section::System => self.system.as_ref().map(|v| v.read(cx).dump(cx)),
            Section::Skills => self.skills.as_ref().map(|v| v.read(cx).dump(cx)),
            Section::Prompts => self.prompts.as_ref().map(|v| v.read(cx).dump(cx)),
        };
        json!({
            "section": self.section.key(),
            "project": self.scope.project,
            "loaded": bootstrap.last().is_some(),
            "error": bootstrap.error().map(|e| &e.message),
            "navCollapsed": self.nav_collapsed,
            "scopeShown": self.section != Section::Prompts,
            "scopeOpen": self.scope_open,
            "counts": { "agents": agents, "system": system, "skills": skills, "prompts": prompts },
            "view": view,
            "footer": self.footer.as_ref().map(|f| f.read(cx).dump(cx)),
        })
    }
}

const GLOBAL: &str = "Global · all projects";

/// `RepoAvatar`'s initial; the GitHub owner image isn't loaded.
fn avatar(name: &str, t: Tokens) -> impl IntoElement {
    let initial = name
        .trim()
        .chars()
        .next()
        .map_or("?".to_string(), |c| c.to_uppercase().collect());
    div()
        .size(px(14.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .bg(t.edge)
        .text_size(px(7.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(t.ink_dim)
        .child(initial)
}

/// `PageError`.
fn page_error(error: &UiError, cx: &App) -> AnyElement {
    let t = tokens(cx);
    div()
        .p(px(32.0))
        .child(tracked(
            "workshop-error",
            div()
                .relative()
                .rounded(px(3.0))
                .border_1()
                .border_color(t.bad.opacity(0.3))
                .bg(t.bad.opacity(0.1))
                .p(px(12.0))
                .typed(Type::Body)
                .child(div().text_color(t.bad).child(error.message.clone()))
                .children(
                    error
                        .remedy
                        .clone()
                        .map(|r| div().mt(px(4.0)).text_color(t.ink_dim).child(r)),
                ),
        ))
        .into_any_element()
}

impl Render for WorkshopPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let bootstrap = self.services.settings.read(cx).bootstrap.read(cx);
        if bootstrap.last().is_none() {
            let body = match bootstrap.error() {
                Some(error) => page_error(error, cx),
                None => div()
                    .flex()
                    .justify_center()
                    .p(px(48.0))
                    .text_color(t.ink_dim)
                    .child(icon(Key::Loading, Size::Md))
                    .into_any_element(),
            };
            return tracked("workshop", div().relative().size_full().child(body));
        }
        let shown = self.shown(window, cx);
        let nav = (!self.nav_collapsed).then(|| {
            let (action, filters) = match &shown {
                Shown::Agents(v) => v.update(cx, |v, cx| {
                    (v.nav_action(window, cx), v.nav_filters(window, cx))
                }),
                Shown::Skills(v) => v.update(cx, |v, cx| {
                    (v.nav_action(window, cx), v.nav_filters(window, cx))
                }),
                Shown::Prompts(v) => v.update(cx, |v, cx| {
                    (v.nav_action(window, cx), v.nav_filters(window, cx))
                }),
            };
            self.render_nav(action, filters, window, cx)
        });
        let body = match shown {
            Shown::Agents(v) => v.into_any_element(),
            Shown::Skills(v) => v.into_any_element(),
            Shown::Prompts(v) => v.into_any_element(),
        };
        tracked(
            "workshop",
            div()
                .relative()
                .size_full()
                .min_h_0()
                .flex()
                .children(nav)
                .child(div().flex_1().min_w_0().min_h_0().flex().child(body)),
        )
    }
}
