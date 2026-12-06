//! The sidebar (`Root.tsx`'s rail and project panel) and Open Project.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, Div, Entity, FontWeight, Hsla, Image, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu};
use hyprlayer_client::hosts::HostsFile;
use hyprlayer_core::repos::RepoPathStatus;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_models::PtyAgentState;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::picture::picture;
use hyprlayer_ui::ring::ring;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{danger_menu_item, menu_item, sized_menu, tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::features::dashboard::{self, fleet::Activity};
use crate::features::hosts::domain::{server_rows, RowState};
use crate::features::session::tab::SessionTab;
use crate::navigation::{Drawer, NavEvent, Navigation, Route};
use agents::Status;

pub mod add;
mod agents;
pub mod browse;
pub mod path;
pub mod remove;
pub mod settings;

pub use add::Mode;

const RAIL_W: f32 = 48.0;

/// `WorkstreamGitChip`: unreadable, then the diff, then dirty, then unpushed; only the diff is meta.
pub fn git_chip_typed(view: &WorkstreamView) -> Option<(String, Type)> {
    let git = &view.git;
    if git.unreadable.is_some() {
        Some(("?".into(), Type::Ui))
    } else if git.additions + git.deletions > 0 {
        Some((format!("+{} -{}", git.additions, git.deletions), Type::Meta))
    } else if git.dirty > 0 {
        Some((format!("●{}", git.dirty), Type::Ui))
    } else if git.unpushed > 0 {
        Some((format!("↑{}", git.unpushed), Type::Ui))
    } else {
        None
    }
}

pub fn git_chip(view: &WorkstreamView) -> Option<String> {
    git_chip_typed(view).map(|(text, _)| text)
}

/// `RAIL_ICON_BASE`; `railNavClass` marks the active item with a bar, never a fill.
fn rail_tile(id: &'static str, key: Key) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .size(zpx(32.0))
        .rounded(zpx(10.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .child(icon(key, Size::Rail))
}

fn rail_button(
    id: &'static str,
    key: Key,
    title: &'static str,
    active: bool,
    t: Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    tracked(
        id,
        rail_tile(id, key)
            .tooltip(tip(title))
            .text_color(if active { t.ink } else { t.ink_dim })
            .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
            .when(active, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(zpx(-8.0))
                        .top_0()
                        .w(zpx(2.0))
                        .h(zpx(32.0))
                        .rounded_r_full()
                        .bg(t.accent),
                )
            })
            .on_click(move |_, window, cx| on_click(window, cx)),
    )
}

/// `WorkstreamGitChip`, in the same priority as `git_chip_typed`; a zero side is left out.
fn git_chip_view(t: Tokens, view: &WorkstreamView) -> Option<AnyElement> {
    let git = &view.git;
    let text = |token: Type, color: Hsla, text: String| {
        div()
            .flex_none()
            .typed(token)
            .font_weight(FontWeight::MEDIUM)
            .text_color(color)
            .child(text)
            .into_any_element()
    };
    let side = |n: u32, sign: char, color: Hsla| {
        (n > 0).then(|| div().text_color(color).child(format!("{sign}{n}")))
    };
    if git.unreadable.is_some() {
        Some(text(Type::Ui, t.warn_ink, "?".into()))
    } else if git.additions + git.deletions > 0 {
        Some(
            div()
                .flex_none()
                .flex()
                .gap(zpx(4.0))
                .typed(Type::Meta)
                .font_weight(FontWeight::MEDIUM)
                .children(side(git.additions, '+', t.diff_add))
                .children(side(git.deletions, '-', t.diff_del))
                .into_any_element(),
        )
    } else if git.dirty > 0 {
        Some(text(Type::Ui, t.ink_dim, format!("●{}", git.dirty)))
    } else if git.unpushed > 0 {
        Some(text(Type::Ui, t.accent, format!("↑{}", git.unpushed)))
    } else {
        None
    }
}

/// The size asked of the server, drawn at both 16 and 22 so one read serves every row.
pub(crate) const AVATAR_PX: u32 = 128;

/// `RepoAvatar`'s fallback: the project's initial on a filled square.
fn letter_tile(name: &str, size: f32, radius: f32, t: Tokens) -> Div {
    let letter = name
        .chars()
        .next()
        .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());
    div()
        .relative()
        .flex_none()
        .size(zpx(size))
        .rounded(zpx(radius))
        .flex()
        .items_center()
        .justify_center()
        .bg(t.edge)
        .text_size(zpx((size * 0.5).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink_dim)
        .child(letter)
}

/// `RepoAvatar`: the owner's picture once it is in hand, else the letter tile,
/// tracked as `<kind>-avatar:<key>` and `<kind>-avatar-letter:<key>`.
fn avatar(
    name: &str,
    source: Option<Arc<Image>>,
    size: f32,
    radius: f32,
    kind: &str,
    key: &str,
    t: Tokens,
) -> AnyElement {
    let Some(source) = source else {
        return tracked(
            format!("{kind}-avatar-letter:{key}"),
            letter_tile(name, size, radius, t),
        )
        .into_any_element();
    };
    let owned = name.to_string();
    let fallback = move || letter_tile(&owned, size, radius, t).into_any_element();
    tracked(
        format!("{kind}-avatar:{key}"),
        div()
            .relative()
            .flex_none()
            .size(zpx(size))
            .child(picture(source, size, radius, fallback)),
    )
    .into_any_element()
}

impl Navigation {
    pub fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let nav = cx.entity();
        let (library, on_project) = (
            self.route == Route::Library,
            self.route.project_path().is_some(),
        );
        let multiplexed = (self.settings.read(cx).last()).is_some_and(|s| s.multiplexer.enabled);
        let (home, home_title) = match multiplexed {
            true => (
                Key::Multiplexer,
                "Home · Multiplexer mode on (Settings → Advanced)",
            ),
            false => (Key::Home, "Home"),
        };
        let panel_shown = match self.compact() {
            true => self.drawer == Some(Drawer::Project),
            false => !self.state.sidebar_collapsed,
        };
        let projects_title = match (on_project, panel_shown) {
            (false, _) => "Projects",
            (true, true) => "Hide projects panel",
            (true, false) => "Show projects panel",
        };
        let rail = div()
            .w(zpx(RAIL_W))
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(zpx(12.0))
            .py(zpx(10.0))
            .border_r_1()
            .border_color(t.edge)
            .bg(t.surface)
            .child(tracked(
                "rail-home",
                rail_tile("rail-home", home)
                    .tooltip(tip(home_title))
                    .bg(t.accent)
                    .text_color(t.accent_ink)
                    .shadow_sm()
                    .on_click({
                        let nav = nav.clone();
                        move |_, _, cx| nav.update(cx, |n, cx| n.go(Route::Home, cx))
                    }),
            ))
            .child(rail_button(
                "rail-projects",
                Key::Projects,
                projects_title,
                on_project,
                t,
                {
                    let nav = nav.clone();
                    move |_, cx| {
                        nav.update(cx, |n, cx| {
                            if n.route.project_path().is_some() {
                                n.toggle_project_sidebar(cx);
                            } else {
                                n.state.sidebar_collapsed = false;
                                n.save();
                                let first =
                                    n.projects.read(cx).last().and_then(|p| p.first().cloned());
                                if let Some(p) = first {
                                    n.go(Route::project(&p.path), cx);
                                    // Compact, the panel is a drawer, so the button opens that.
                                    if n.compact() && n.route.project_path().is_some() {
                                        n.set_drawer(Some(Drawer::Project));
                                    }
                                }
                            }
                        })
                    }
                },
            ))
            .child(rail_button(
                "rail-library",
                Key::Library,
                "Library",
                library,
                t,
                {
                    let nav = nav.clone();
                    move |_, cx| {
                        nav.update(cx, |n, cx| {
                            let to = if n.route == Route::Library {
                                Route::Home
                            } else {
                                Route::Library
                            };
                            n.go(to, cx)
                        })
                    }
                },
            ))
            .child(div().flex_1())
            .child(div().flex().flex_col().children(server_buttons(self, cx)));
        let panel = self.sidebar_width().map(|w| {
            let handle = (!self.narrow()).then(|| self.sidebar_handle(w, cx));
            div()
                .relative()
                .flex()
                .child(self.render_panel(w, cx))
                .children(handle)
        });
        div().flex_none().flex().child(rail).children(panel)
    }

    pub(crate) fn render_panel(&mut self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let nav = cx.entity();
        let projects = self.projects.read(cx).last().cloned();
        let all = self
            .workstreams
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let header = div()
            .flex_none()
            .h(zpx(36.0))
            .pl(zpx(16.0))
            .pr(zpx(12.0))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .typed(Type::Title)
                    .text_color(t.ink_dim)
                    .child("Projects"),
            )
            .child(tracked(
                "projects-add",
                div()
                    .id("projects-add")
                    .relative()
                    .size(zpx(24.0))
                    .rounded(zpx(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(t.ink_dim)
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.add_project(Mode::Clone, None, window, cx)
                    }))
                    .child(icon(Key::Add, Size::Sm)),
            ));
        let mut body = div()
            .id("projects-rows")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pt(zpx(8.0))
            .flex()
            .flex_col();
        match projects {
            None => body = body.child(self.empty(t, "Loading…", Type::Ui)),
            Some(p) if p.is_empty() && self.setup_required => {
                body = body.child(self.setup_link(t, cx))
            }
            Some(p) if p.is_empty() => {
                body = body.child(self.empty(t, "No projects mapped yet.", Type::Body))
            }
            Some(projects) => {
                body = body.children(self.render_pins(&all, &projects, cx));
                for (at, project) in projects.iter().enumerate() {
                    let last = at + 1 == projects.len();
                    body = body.children(self.render_project(project, &all, last, nav.clone(), cx));
                }
            }
        }
        tracked(
            "projects",
            div()
                .id("projects")
                .relative()
                .w(zpx(width))
                .flex_none()
                .flex()
                .flex_col()
                .bg(t.panel)
                .child(header)
                .child(body)
                // The aside's `border-r` draws over its content, which keeps the full width.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(zpx(1.0))
                        .bg(t.edge),
                ),
        )
        .into_any_element()
    }

    fn empty(&self, t: Tokens, text: &'static str, token: Type) -> AnyElement {
        div()
            .px(zpx(16.0))
            .py(zpx(4.0))
            .typed(token)
            .text_color(t.ink_dim)
            .child(text)
            .into_any_element()
    }

    /// The CLI isn't configured, so the empty list leads back to setup.
    fn setup_link(&self, t: Tokens, cx: &mut Context<Self>) -> AnyElement {
        div()
            .px(zpx(8.0))
            .py(zpx(6.0))
            .flex()
            .child(tracked(
                "setup-required",
                div()
                    .id("setup-required")
                    .relative()
                    .typed(Type::Body)
                    .text_color(t.ink_4)
                    .underline()
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(NavEvent::OpenSetup)))
                    .child("Setup required."),
            ))
            .into_any_element()
    }

    fn render_pins(
        &mut self,
        all: &[WorkstreamView],
        projects: &[ProjectView],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let pinned: Vec<&WorkstreamView> = self
            .state
            .pins
            .iter()
            .filter_map(|id| all.iter().find(|w| &w.item.id == id))
            .collect();
        if pinned.is_empty() {
            return Vec::new();
        }
        let collapsed = self.state.pins_collapsed;
        // The rows' closure cannot take `&mut self`, so the reads start here.
        let mut pictures: HashMap<String, Option<Arc<Image>>> = HashMap::new();
        for w in &pinned {
            let path = &w.item.project_path;
            if !pictures.contains_key(path) {
                let picture = self.avatar_of(projects.iter().find(|p| &p.path == path), cx);
                pictures.insert(path.clone(), picture);
            }
        }
        let header = div()
            .id("pins-header")
            .w_full()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .px(zpx(8.0))
            .py(zpx(4.0))
            .rounded(zpx(6.0))
            .cursor_pointer()
            .typed(Type::Label)
            .text_color(t.ink_dim)
            .hover(move |s| s.text_color(t.ink))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.pins_collapsed = !this.state.pins_collapsed;
                this.save();
                cx.notify();
            }))
            .child(icon(
                if collapsed {
                    Key::ChevronRight
                } else {
                    Key::ChevronDown
                },
                Size::Xs,
            ))
            .child(icon(Key::Pin, Size::Xs))
            .child("PINNED");
        let rows = pinned.into_iter().filter(|_| !collapsed).map(|w| {
            let id = w.item.id.clone();
            let picture = pictures.get(&w.item.project_path).cloned().flatten();
            let project = projects
                .iter()
                .find(|p| p.path == w.item.project_path)
                .map(|p| p.mapped_name.clone())
                .unwrap_or_default();
            let active = self.route.item() == Some(id.as_str());
            let dot = self.row_dot(&id, format!("pins-dot:{id}"), &t, cx);
            let key = format!("pins:{id}");
            tracked(
                key.clone(),
                div()
                    .id(SharedString::from(key))
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .px(zpx(8.0))
                    .py(zpx(6.0))
                    .rounded(zpx(8.0))
                    .cursor_pointer()
                    .typed(Type::Body)
                    .when_else(
                        active,
                        |el| el.bg(t.accent.opacity(0.15)).text_color(t.ink),
                        |el| el.text_color(t.ink_dim),
                    )
                    .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_workstream(&id, cx)))
                    .child(dot)
                    .child(avatar(&project, picture, 16.0, 4.0, "pin", &w.item.id, t))
                    .child(
                        div()
                            .flex_none()
                            .max_w(zpx(96.0))
                            .truncate()
                            .text_color(t.ink_dim.opacity(0.7))
                            .child(project),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.ink_dim.opacity(0.7))
                            .child(icon(Key::ChevronRight, Size::Xs)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(w.item.title.clone()),
                    )
                    .children(git_chip_view(t, w)),
            )
            .into_any_element()
        });
        vec![div()
            .mx(zpx(8.0))
            .mb(zpx(4.0))
            .pb(zpx(6.0))
            .border_b_1()
            .border_color(t.edge.opacity(0.6))
            .child(header)
            .children(rows.collect::<Vec<_>>())
            .into_any_element()]
    }

    fn render_project(
        &mut self,
        project: &ProjectView,
        all: &[WorkstreamView],
        last: bool,
        nav: gpui::Entity<Navigation>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let path = project.path.clone();
        let picture = self.avatar_of(Some(project), cx);
        let agents = self.agent_rows(&path, all, cx);
        let needs = agents
            .iter()
            .filter(|a| a.status == Status::NeedsYou)
            .count();
        let collapsed = self.state.collapsed_projects.contains(&path);
        let current =
            self.route.project_path() == Some(path.as_str()) && self.route.item().is_none();
        let key = format!("projects:{path}");
        let toggle = {
            let path = path.clone();
            cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                if !this.state.collapsed_projects.remove(&path) {
                    this.state.collapsed_projects.insert(path.clone());
                }
                this.save();
                cx.notify();
            })
        };
        let menu_nav = nav.clone();
        let menu_path = path.clone();
        let row_group = SharedString::from(format!("project-row:{path}"));
        let add_id = SharedString::from(format!("projects-new:{path}"));
        let head = div()
            .id(SharedString::from(key.clone()))
            .relative()
            .w_full()
            .h(zpx(agents::ROW_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(9.0))
            .pl(zpx(16.0))
            .pr(zpx(14.0))
            .bg(t.panel.blend(t.panel_2.opacity(0.6)))
            .when(!(last && (collapsed || agents.is_empty())), |el| {
                el.border_b_1().border_color(t.edge)
            })
            .cursor_pointer()
            .group(row_group.clone())
            .typed(Type::Body)
            .when_else(
                current,
                |el| {
                    el.child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(zpx(3.0))
                            .bg(t.accent),
                    )
                },
                |el| el.hover(move |s| s.bg(t.panel_2)),
            )
            .on_click(cx.listener({
                let path = path.clone();
                move |this, _, _, cx| {
                    this.go(Route::project(&path), cx);
                    cx.emit(NavEvent::ProjectClicked(path.clone()));
                }
            }))
            .child(avatar(
                &project.mapped_name,
                picture,
                22.0,
                6.0,
                "project",
                &path,
                t,
            ))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(t.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(project.mapped_name.clone()),
            )
            .when(!project.exists_on_disk, |el| {
                el.child(div().flex_none().size(zpx(6.0)).rounded_full().bg(t.warn))
            })
            .child(
                div()
                    .flex_none()
                    .typed(Type::Ui)
                    .tabular()
                    .text_color(t.ink_4)
                    .child(agents.len().to_string()),
            )
            .child(div().flex_1())
            .when(collapsed && needs > 0, |el| {
                el.child(
                    div()
                        .flex_none()
                        .typed(Type::Label)
                        .text_color(t.warn_ink)
                        .child(format!("{needs} needs you")),
                )
            })
            .child(tracked(
                add_id.clone(),
                div()
                    .id(add_id)
                    .flex_none()
                    .size(zpx(24.0))
                    .rounded(zpx(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .invisible()
                    .group_hover(row_group, |s| s.visible())
                    .text_color(t.ink_dim)
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .on_click(cx.listener({
                        let path = path.clone();
                        move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.go(Route::project(&path), cx);
                            this.new_workstream(window, cx)
                        }
                    }))
                    .child(icon(Key::Add, Size::Sm)),
            ))
            .child(
                div()
                    .id(SharedString::from(format!("projects-toggle:{path}")))
                    .flex_none()
                    .h(zpx(20.0))
                    .w(zpx(16.0))
                    .rounded(zpx(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(t.ink_dim)
                    .hover(move |s| s.text_color(t.ink))
                    .when(!agents.is_empty(), |el| {
                        el.on_click(toggle).child(icon(
                            if collapsed {
                                Key::ChevronRight
                            } else {
                                Key::ChevronDown
                            },
                            Size::Xs,
                        ))
                    }),
            )
            .context_menu(move |menu, window, _| {
                let (open, new, settings, remove) = (
                    menu_nav.clone(),
                    menu_nav.clone(),
                    menu_nav.clone(),
                    menu_nav.clone(),
                );
                let (p1, p2, p3, p4) = (
                    menu_path.clone(),
                    menu_path.clone(),
                    menu_path.clone(),
                    menu_path.clone(),
                );
                sized_menu(menu, window)
                    .item(menu_item("menu:open", "Open").on_click(move |_, _, cx| {
                        open.update(cx, |n, cx| n.go(Route::project(&p1), cx))
                    }))
                    .item(
                        menu_item("menu:new-workstream", "New workstream…").on_click(
                            move |_, window, cx| {
                                new.update(cx, |n, cx| {
                                    n.go(Route::project(&p2), cx);
                                    n.new_workstream(window, cx)
                                })
                            },
                        ),
                    )
                    .item(
                        menu_item("menu:project-settings", "Project settings…").on_click(
                            move |_, window, cx| {
                                settings.update(cx, |n, cx| n.project_settings(&p3, window, cx))
                            },
                        ),
                    )
                    .item(
                        danger_menu_item("menu:remove-project", "Remove project…").on_click(
                            move |_, window, cx| {
                                remove.update(cx, |n, cx| n.remove_project_dialog(&p4, window, cx))
                            },
                        ),
                    )
            });
        let mut out = vec![tracked(key, head).into_any_element()];
        if !collapsed {
            for (at, row) in agents.iter().enumerate() {
                let end = last && at + 1 == agents.len();
                out.push(self.render_agent_row(project, row, end, nav.clone(), cx));
            }
        }
        out
    }

    pub fn toggle_pin(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(at) = self.state.pins.iter().position(|p| p == id) {
            self.state.pins.remove(at);
        } else {
            self.state.pins.push(id.to_string());
        }
        self.save();
        cx.notify();
    }

    /// The sidebar row dot's activity: `WorkstreamActivityDot`'s open-session and server candidates.
    pub fn row_activity(&self, workstream: &str, cx: &App) -> Option<Activity> {
        let registry = self.sessions.read(cx).last().map_or(&[][..], Vec::as_slice);
        let open = (self.tab_views().into_iter())
            .filter_map(SessionTab::of)
            .filter_map(|tab| {
                let entry = (tab.read(cx).model()?.read(cx).entry())
                    .filter(|e| e.workstream_id == workstream)?;
                let goal = (registry.iter())
                    .find(|a| a.session.id == entry.id)
                    .and_then(|a| a.session.goal.as_ref());
                dashboard::fleet::classify(entry, goal)
            })
            .max();
        let server =
            dashboard::fleet::server_activity(registry, dashboard::ptys(self, cx), workstream);
        [open, server]
            .into_iter()
            .flatten()
            .max_by_key(|a| a.priority())
    }

    /// `ActivityDot idle="dot"`; a running one pulses as `animate-work-pulse` does.
    fn row_dot(&self, workstream: &str, key: String, t: &Tokens, cx: &App) -> AnyElement {
        let activity = self.row_activity(workstream, cx);
        let fill = activity_fill(activity, t);
        dashboard::dot(key, 6.0, fill, activity.is_some_and(Activity::running))
    }

    /// A non-git folder imports as a folder project; git setup stays AddProjectDialog's opt-in.
    pub fn import_project(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.rpc(
            move |c| async move {
                match c.inspect_repo_path(path.clone()).await? {
                    RepoPathStatus::NonGit => c.import_local_folder(path, None).await,
                    _ => c.import_project(path, None, None, None, None, None).await,
                }
            },
            |this, result, _, cx| match result {
                Ok(project) => {
                    this.leads.update(cx, |q, cx| q.invalidate(cx));
                    this.go(Route::project(&project.path), cx)
                }
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }
}

/// `ActivityDot idle="dot"`'s colour.
pub fn activity_fill(activity: Option<Activity>, t: &Tokens) -> Hsla {
    match activity {
        Some(Activity::NeedsYou) => t.warn,
        Some(Activity::Working) => t.stages.working,
        Some(Activity::Background) => t.tints.background,
        Some(Activity::Error) => t.bad,
        Some(Activity::Review) => t.ok,
        None => t.ink_dim.opacity(0.4),
    }
}

/// Attach PR… or Change PR… (when `attachable`), then Detach PR #N, as both the sidebar's and
/// the board card's menus list them.
pub fn pr_items(
    menu: PopupMenu,
    nav: &Entity<Navigation>,
    id: &str,
    pr: Option<u32>,
    attachable: bool,
) -> PopupMenu {
    let (attach, detach) = (nav.clone(), nav.clone());
    let (i1, i2) = (id.to_string(), id.to_string());
    let (item, label) = match pr {
        None => ("menu:attach-pr", "Attach PR…"),
        Some(_) => ("menu:change-pr", "Change PR…"),
    };
    menu.when(attachable, |menu| {
        menu.item(menu_item(item, label).on_click(move |_, window, cx| {
            attach.update(cx, |n, cx| n.attach_pr_dialog(&i1, window, cx))
        }))
    })
    .when_some(pr, |menu, number| {
        menu.item(
            menu_item("menu:detach-pr", format!("Detach PR #{number}")).on_click(
                move |_, window, cx| detach.update(cx, |n, cx| n.detach_pr(&i2, window, cx)),
            ),
        )
    })
}

/// A stable dot colour per server, from the same hash as a workstream's hue.
fn server_colour(key: &str) -> Hsla {
    const DOTS: [u32; 6] = [0xff7ac6, 0x7ab8ff, 0xd6c9a0, 0x7be0a6, 0xb38cff, 0xff9f6b];
    let hash = key.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    gpui::rgb(DOTS[hash as usize % DOTS.len()]).into()
}

/// The rail's servers (the mock's `.rbtn` and `.ring`): a monogram in the server's colour inside
/// a CPU ring, its agent count in a pill, and a tooltip with the load. Only the connected server
/// reports stats; the rest show a dim empty ring and no count.
pub(crate) fn server_buttons(
    nav: &mut Navigation,
    cx: &mut Context<Navigation>,
) -> Vec<AnyElement> {
    let t = tokens(cx);
    let hosts = nav.hosts.clone();
    let stats = nav.host_stats(cx);
    let agents = nav.sessions.read(cx).last().map_or(0, |s| {
        s.iter().filter(|a| a.session.archived_at.is_none()).count()
    }) + dashboard::ptys(nav, cx)
        .iter()
        .filter(|p| p.state != PtyAgentState::Exited)
        .count();
    let (rows, file) = {
        let h = hosts.read(cx);
        (
            server_rows(&h.file, h.link(cx).as_ref(), &h.checks),
            h.file.clone(),
        )
    };
    rows.into_iter()
        .map(|row| {
            let id = SharedString::from(format!("servers:{}", row.key));
            let colour = server_colour(&row.key);
            let monogram = row
                .name
                .chars()
                .next()
                .map_or("?".to_string(), |c| c.to_uppercase().to_string());
            let cpu = row
                .is_connected
                .then(|| stats.as_ref().and_then(|s| s.cpu_percent))
                .flatten();
            let memory = row
                .is_connected
                .then(|| {
                    stats
                        .as_ref()
                        .filter(|s| s.memory_total > 0.0)
                        .map(|s| s.memory_used / s.memory_total * 100.0)
                })
                .flatten();
            let hot = cpu.is_some_and(|c| c >= 80.0);
            let tooltip = match (row.is_connected, cpu) {
                (true, Some(c)) => format!(
                    "{} · {:.0}% cpu{} · {agents} agents",
                    row.name,
                    c,
                    memory.map_or(String::new(), |m| format!(" · {m:.0}% mem"))
                ),
                (true, None) => format!("{} · {agents} agents", row.name),
                _ => row.name.clone(),
            };
            let can = !row.is_connected && row.state != RowState::Unreachable;
            let active = row.host.as_ref().map(|h| h.destination.clone());
            let (hosts, file) = (hosts.clone(), file.clone());
            let el = div()
                .id(id.clone())
                .relative()
                .flex_none()
                .size(zpx(44.0))
                .flex()
                .items_center()
                .justify_center()
                .tooltip(tip(tooltip))
                .when_else(
                    row.is_connected,
                    |el| {
                        el.bg(t.panel_2).child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(zpx(2.0))
                                .bg(t.ink),
                        )
                    },
                    |el| el.hover(move |s| s.bg(t.accent_soft)),
                )
                .child(
                    div()
                        .relative()
                        .size(zpx(34.0))
                        .child(ring(
                            34.0,
                            3.0,
                            cpu.map_or(0.0, |c| c / 100.0),
                            t.edge,
                            if hot { t.warn } else { t.ink_dim },
                        ))
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(zpx(11.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(colour)
                                .child(monogram),
                        )
                        .children(row.is_connected.then(|| {
                            div()
                                .absolute()
                                .right(zpx(-3.0))
                                .bottom(zpx(-3.0))
                                .px(zpx(3.0))
                                .rounded(zpx(6.0))
                                .border_1()
                                .border_color(t.line_strong)
                                .bg(t.surface)
                                .typed(Type::Meta)
                                .text_size(zpx(8.5))
                                .text_color(t.ink_dim)
                                .child(agents.to_string())
                        })),
                )
                .when(can, |el| {
                    el.cursor_pointer().on_click(move |_, _, cx| {
                        let file = HostsFile {
                            active: active.clone(),
                            local_profile: None,
                            ..file.clone()
                        };
                        hosts.update(cx, |h, cx| h.request_switch(file, cx))
                    })
                });
            tracked(id, el).into_any_element()
        })
        .collect()
}
