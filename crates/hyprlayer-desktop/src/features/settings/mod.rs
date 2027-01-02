//! Settings (`features/settings`): the section nav and one page per section, shown on
//! `Route::Settings`. `Navigation::open_settings` picks the section, and the harness for G7's
//! sign-in card.

mod about;
mod agent_control;
mod appearance;
mod binaries;
pub(crate) mod branch_types;
pub(crate) mod bundle;
pub(crate) mod cli_agents;
mod general;
mod git;
mod goals;
mod harnesses;
pub(crate) use harnesses::{open_lead_codex_login, open_lead_login};
mod keyboard;
mod lead;
mod models;
mod notifications;
pub(crate) mod reauth;
mod storage;
mod ui;
mod updates;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, Window, div,
};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::rows;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{self, Type, Typed as _};
use serde_json::{Value, json};

use crate::connection::Connection;
use crate::features::hosts::Hosts;
use crate::features::hosts::ServersPage;
use crate::features::hosts::domain::server_rows;
use crate::io::Io;
use crate::navigation::Navigation;
use crate::settings_store::Settings;
use crate::workshop_state::Section as WorkshopSection;
use ui::Menus;

pub fn default_harnesses(
    features: &hyprlayer_proto::Features,
) -> impl Iterator<Item = (&'static str, &'static str)> {
    let features = *features;
    hyprlayer_models::Harness::ALL
        .into_iter()
        .map(|h| (h.as_str(), h.full_name()))
        .chain(std::iter::once(("ollama", "Ollama")))
        .filter(move |(key, _)| features.supports_harness(key))
}

pub(super) fn live_features(
    connection: &Entity<Connection>,
    cx: &App,
) -> hyprlayer_proto::Features {
    connection
        .read(cx)
        .client()
        .map(|c| c.server_features())
        .unwrap_or_default()
}

pub use crate::navigation::SettingsSection as Section;

impl Section {
    /// `SettingsPageHeading`: the page's title and its one-line description.
    fn heading(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::General => ("General", None),
            Self::Appearance => ("Appearance", None),
            Self::Keyboard => ("Keyboard", Some("Click a shortcut to change it.")),
            Self::Notifications => (
                "Notifications",
                Some("Desktop notifications from your system."),
            ),
            Self::Harnesses => ("Harnesses", Some("Sign-in and defaults for each harness.")),
            Self::Lead => (
                "Lead Engineer",
                Some("Defaults for every project. Projects can override them."),
            ),
            Self::AgentControl => (
                "Agent access",
                Some("What agents can do with other agents."),
            ),
            Self::Goals => ("Goals", Some("Limits that keep a goal from running away.")),
            Self::CliAgents => (
                "CLI agents",
                Some("Agents in terminal tabs instead of the chat."),
            ),
            Self::Git => ("Git", Some("Defaults for every project.")),
            Self::Storage => (
                "Storage",
                Some("Where worktrees and cloned projects live on this server."),
            ),
            Self::Servers => ("Servers", None),
            Self::Binaries => ("Tools", Some("The command-line tools the app runs.")),
            Self::About => ("About", Some("Version, updates and diagnostics.")),
        }
    }

    pub fn id(self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default()
    }
}

/// A `SettingsNav` row: a section of this page, or the link out to the Workshop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavEntry {
    Section(Section),
    Workshop,
}

/// A `SETTINGS_NAV_GROUPS` group: its heading, then its rows.
struct NavGroup {
    id: &'static str,
    label: &'static str,
    entries: &'static [(NavEntry, &'static str, Key)],
}

/// `SETTINGS_NAV_GROUPS`, in nav order.
const NAV: [NavGroup; 4] = [
    NavGroup {
        id: "app",
        label: "App",
        entries: &[
            (NavEntry::Section(Section::General), "General", Key::Sliders),
            (
                NavEntry::Section(Section::Appearance),
                "Appearance",
                Key::Appearance,
            ),
            (
                NavEntry::Section(Section::Keyboard),
                "Keyboard",
                Key::Keyboard,
            ),
            (
                NavEntry::Section(Section::Notifications),
                "Notifications",
                Key::Notifications,
            ),
        ],
    },
    NavGroup {
        id: "agents",
        label: "Agents",
        entries: &[
            (
                NavEntry::Section(Section::Harnesses),
                "Harnesses",
                Key::Agents,
            ),
            (NavEntry::Section(Section::Lead), "Lead Engineer", Key::Lead),
            (
                NavEntry::Section(Section::AgentControl),
                "Agent access",
                Key::Permissions,
            ),
            (NavEntry::Section(Section::Goals), "Goals", Key::Goal),
            (
                NavEntry::Section(Section::CliAgents),
                "CLI agents",
                Key::Terminal,
            ),
            (NavEntry::Workshop, "Workshop", Key::Workshop),
        ],
    },
    NavGroup {
        id: "projects",
        label: "Projects",
        entries: &[
            (NavEntry::Section(Section::Git), "Git", Key::Branch),
            (NavEntry::Section(Section::Storage), "Storage", Key::Folder),
        ],
    },
    NavGroup {
        id: "connection",
        label: "Connection",
        entries: &[
            (NavEntry::Section(Section::Servers), "Servers", Key::Server),
            (NavEntry::Section(Section::Binaries), "Tools", Key::Tool),
            (NavEntry::Section(Section::About), "About", Key::Info),
        ],
    },
];

pub use crate::navigation::HarnessTab;

/// What a section's page is handed.
#[derive(Clone)]
pub struct Ctx {
    pub settings: Entity<Settings>,
    pub connection: Entity<Connection>,
    pub io: Io,
    pub nav: WeakEntity<Navigation>,
    pub page: WeakEntity<SettingsPage>,
    pub menus: Entity<Menus>,
    pub updates: Entity<crate::update::Updates>,
    /// The page body's scroller, so a section can bring what it just opened into view.
    pub scroll: gpui::ScrollHandle,
    pub reveal_critters: Rc<Cell<bool>>,
}

/// A section's page and its slice of the drive bridge's `state`.
pub trait Tab: Render {
    fn dump(&self, cx: &App) -> Value;
}

impl Tab for ServersPage {
    fn dump(&self, cx: &App) -> Value {
        ServersPage::dump(self, cx)
    }
}

#[derive(Clone)]
struct Page {
    view: AnyView,
    dump: Rc<dyn Fn(&App) -> Value>,
}

impl Page {
    fn new<T: Tab>(entity: Entity<T>) -> Self {
        let read = entity.clone();
        Self {
            view: entity.into(),
            dump: Rc::new(move |cx| read.read(cx).dump(cx)),
        }
    }
}

pub struct SettingsPage {
    ctx: Ctx,
    pub section: Section,
    pub harness: HarnessTab,
    pub reauth: Option<reauth::Reauth>,
    hosts: Entity<Hosts>,
    pages: HashMap<Section, Page>,
}

impl SettingsPage {
    pub fn new(
        nav: WeakEntity<Navigation>,
        settings: Entity<Settings>,
        updates: Entity<crate::update::Updates>,
        hosts: Entity<Hosts>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&hosts, |_, _, cx| cx.notify()).detach();
        let (connection, io) = {
            let s = settings.read(cx);
            (s.connection.clone(), s.io.clone())
        };
        let menus = cx.new(|_| Menus::default());
        cx.observe(&menus, |_, _, cx| cx.notify()).detach();
        Self {
            ctx: Ctx {
                settings,
                connection,
                io,
                nav,
                page: cx.weak_entity(),
                menus,
                updates,
                scroll: gpui::ScrollHandle::new(),
                reveal_critters: Rc::new(Cell::new(false)),
            },
            section: Section::General,
            harness: HarnessTab::Claude,
            reauth: None,
            hosts,
            pages: HashMap::new(),
        }
    }

    pub fn reveal_critters(&mut self, cx: &mut Context<Self>) {
        self.ctx.reveal_critters.set(true);
        cx.notify();
    }

    pub fn show(&mut self, section: Section, harness: Option<HarnessTab>, cx: &mut Context<Self>) {
        let entering_general = section == Section::General && self.section != Section::General;
        let entering_appearance =
            section == Section::Appearance && self.section != Section::Appearance;
        self.section = section;
        if let Some(h) = harness {
            self.harness = h;
        }
        self.ctx.menus.update(cx, |m, _| m.open = None);
        if entering_general {
            let nav = self.ctx.nav.clone();
            cx.defer(move |cx| {
                let _ = nav.update(cx, |nav, cx| {
                    if nav.route == crate::navigation::Route::Settings {
                        nav.refresh_browsers(cx);
                    }
                });
            });
        }
        if entering_appearance {
            let nav = self.ctx.nav.clone();
            cx.defer(move |cx| {
                let _ = nav.update(cx, |nav, cx| {
                    if nav.route == crate::navigation::Route::Settings {
                        nav.refresh_omarchy_bar(cx);
                    }
                });
            });
        }
        cx.notify();
    }

    fn page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Page> {
        if let Some(page) = self.pages.get(&self.section) {
            return Some(page.clone());
        }
        let ctx = self.ctx.clone();
        let page = match self.section {
            Section::General => Page::new(cx.new(|cx| general::General::new(&ctx, window, cx))),
            Section::Harnesses => {
                Page::new(cx.new(|cx| harnesses::Harnesses::new(&ctx, window, cx)))
            }
            Section::Git => Page::new(cx.new(|cx| git::Git::new(&ctx, window, cx))),
            Section::Storage => Page::new(cx.new(|cx| storage::Storage::new(&ctx, window, cx))),
            Section::Notifications => {
                Page::new(cx.new(|cx| notifications::Notifications::new(&ctx, window, cx)))
            }
            Section::Goals => Page::new(cx.new(|cx| goals::Goals::new(&ctx, window, cx))),
            Section::Lead => Page::new(cx.new(|cx| lead::Lead::new(&ctx, window, cx))),
            Section::AgentControl => {
                Page::new(cx.new(|cx| agent_control::AgentControl::new(&ctx, window, cx)))
            }
            Section::Keyboard => Page::new(cx.new(|cx| keyboard::Keyboard::new(&ctx, window, cx))),
            Section::Appearance => {
                Page::new(cx.new(|cx| appearance::AppearanceTab::new(&ctx, window, cx)))
            }
            Section::CliAgents => {
                Page::new(cx.new(|cx| cli_agents::CliAgents::new(&ctx, window, cx)))
            }
            Section::About => Page::new(cx.new(|cx| about::About::new(&ctx, window, cx))),
            Section::Binaries => Page::new(cx.new(|cx| binaries::Binaries::new(&ctx, window, cx))),
            Section::Servers => {
                let (hosts, workstreams) = ctx.nav.upgrade().map(|nav| {
                    let nav = nav.read(cx);
                    (nav.hosts.clone(), nav.workstreams.clone())
                })?;
                Page::new(cx.new(|cx| {
                    ServersPage::new(
                        hosts,
                        move |cx| Navigation::worktree_count(&workstreams, cx),
                        window,
                        cx,
                    )
                }))
            }
        };
        self.pages.insert(self.section, page.clone());
        Some(page)
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "section": self.section,
            "harness": self.harness,
            "store": self.ctx.settings.read(cx).dump(),
            "menu": self.ctx.menus.read(cx).open,
            "page": self.pages.get(&self.section).map(|p| (p.dump)(cx)),
        })
    }

    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div()
            .id("settings-nav")
            .w(zpx(246.0))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p(zpx(8.0))
            .flex()
            .flex_col()
            .bg(t.panel)
            .border_r_1()
            .border_color(t.edge)
            .children(NAV.iter().enumerate().map(|(index, group)| {
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .when(index > 0, |el| {
                        el.mt(zpx(10.0)).border_t_1().border_color(t.edge)
                    })
                    .child(ui::nav_group_heading(
                        format!("settings-nav-group:{}", group.id),
                        group.label,
                        index == 0,
                        cx,
                    ))
                    .children(
                        group
                            .entries
                            .iter()
                            .map(|&(entry, label, key)| self.render_nav_row(entry, label, key, cx)),
                    )
            }))
    }

    fn render_nav_row(
        &self,
        entry: NavEntry,
        label: &'static str,
        key: Key,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let (name, selected) = match entry {
            NavEntry::Section(section) => (section.id(), section == self.section),
            NavEntry::Workshop => ("workshop".to_string(), false),
        };
        let id: SharedString = format!("settings-nav:{name}").into();
        tracked(
            id.clone(),
            div()
                .id(gpui::ElementId::Name(id))
                .relative()
                .h(zpx(34.0))
                .pl(zpx(16.0))
                .pr(zpx(12.0))
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .rounded(zpx(4.0))
                .typed(Type::Body)
                .cursor_pointer()
                .overflow_hidden()
                .when(selected, |el| {
                    rows::chosen(el, &t).font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .when(!selected, |el| {
                    el.text_color(t.ink_2)
                        .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                })
                .child(icon(key, Size::Md))
                .child(div().flex_1().truncate().child(label))
                .when(entry == NavEntry::Section(Section::Servers), |el| {
                    el.child(
                        div()
                            .typed(Type::Meta)
                            .font_weight(gpui::FontWeight::NORMAL)
                            .text_color(t.ink_dim)
                            .child(self.server_count(cx).to_string()),
                    )
                })
                .when(entry == NavEntry::Workshop, |el| {
                    el.child(icon(Key::External, Size::Xs).text_color(t.ink_4))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.pick(entry, cx))),
        )
    }

    fn server_count(&self, cx: &App) -> usize {
        let hosts = self.hosts.read(cx);
        server_rows(&hosts.file, hosts.link(cx).as_ref(), &hosts.checks).len()
    }

    fn pick(&mut self, entry: NavEntry, cx: &mut Context<Self>) {
        match entry {
            NavEntry::Section(section) => self.show(section, None, cx),
            NavEntry::Workshop => {
                let _ = self.ctx.nav.update(cx, |nav, cx| {
                    nav.open_workshop(WorkshopSection::default(), None, cx)
                });
            }
        }
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = match self.page(window, cx) {
            Some(page) => page.view.into_any_element(),
            None => div()
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .child("Servers")
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .min_h_0()
            .child(self.render_nav(cx))
            .child(
                div()
                    .id("settings-body")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.ctx.scroll)
                    .child(
                        div()
                            .mx_auto()
                            .max_w(zpx(720.0))
                            .px(zpx(32.0))
                            .py(zpx(24.0))
                            .flex()
                            .flex_col()
                            .gap(zpx(14.0))
                            .child(heading(self.section.heading(), cx))
                            .child(body),
                    ),
            )
    }
}

/// `SettingsPageHeading`: the page title, and under it the description when it has one.
fn heading(
    (title, description): (&'static str, Option<&'static str>),
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .flex()
        .flex_col()
        .gap(zpx(4.0))
        .child(type_scale::title(Type::H3, title.into(), cx).text_color(t.ink))
        .children(description.map(|d| ui::card_desc(d, cx)))
}
