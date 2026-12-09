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
use hyprlayer_core::repos::RepoPathStatus;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::worktree::thoughts_links::LinkStatus;
use hyprlayer_models::WorktreeMode;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::picture::picture;
use hyprlayer_ui::rows::Tier;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{anchor, danger_menu_item, menu_item, sized_menu, tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::features::dashboard::{self, fleet::Activity};
use crate::features::session::tab::SessionTab;
use crate::features::workstreams;
use crate::navigation::{Drawer, NavEvent, Navigation, Route};

pub mod add;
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

/// The project's views, children under their parent, depth-first; `hidden`'s children become roots.
fn tree<'a>(
    project: &str,
    all: &'a [WorkstreamView],
    hidden: Option<&str>,
) -> Vec<(usize, &'a WorkstreamView)> {
    let mine: Vec<&WorkstreamView> = all
        .iter()
        .filter(|w| w.item.project_path == project && hidden != Some(w.item.id.as_str()))
        .collect();
    let has = |id: &str| mine.iter().any(|w| w.item.id == id);
    let mut out = Vec::new();
    fn walk<'a>(
        parent: Option<&str>,
        depth: usize,
        mine: &[&'a WorkstreamView],
        has: &dyn Fn(&str) -> bool,
        out: &mut Vec<(usize, &'a WorkstreamView)>,
    ) {
        for w in mine {
            let p = w.item.parent_workstream_id.as_deref().filter(|p| has(p));
            if p == parent && !out.iter().any(|(_, o)| o.item.id == w.item.id) {
                out.push((depth, *w));
                walk(Some(&w.item.id), depth + 1, mine, has, out);
            }
        }
    }
    walk(None, 0, &mine, &has, &mut out);
    out
}

/// A project's header row. `overflow_hidden` drops its minimum height to zero, so without
/// `flex_none` it shrinks away once the rows overflow the scrolling list.
fn head_frame(id: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .overflow_hidden()
        .rounded(zpx(8.0))
        .pr(zpx(4.0))
        .cursor_pointer()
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

/// The location icon: a worktree's branch, the main checkout, or the main checkout branched off base.
fn location_icon(w: &WorkstreamView, t: Tokens) -> impl IntoElement {
    let item = &w.item;
    let base = item.base_branch.trim_start_matches("origin/");
    let off_base = !item.branch.is_empty() && item.branch != base;
    let detached = w.git.exists && w.git.branch.is_none();
    let (key, color) = match item.worktree_mode {
        WorktreeMode::Inplace if off_base && !detached => (Key::Worktree, t.accent),
        WorktreeMode::Inplace | WorktreeMode::Folder => (Key::MainCheckout, t.ink_dim.opacity(0.7)),
        _ => (Key::Branch, t.ink_dim.opacity(0.7)),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .text_color(color)
        .child(icon(key, Size::Xs))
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
                "Home · Multiplexer mode on (Settings → CLI agents)",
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
            ));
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
                anchor(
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
                    cx,
                ),
            ));
        let mut body = div()
            .id("projects-rows")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(zpx(8.0))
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
                for project in &projects {
                    body = body.children(self.render_project(project, &all, nav.clone(), cx));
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
            .px(zpx(8.0))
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
        nav: gpui::Entity<Navigation>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let path = project.path.clone();
        let picture = self.avatar_of(Some(project), cx);
        let lead_ws = self.lead_for(&path, cx).and_then(|l| l.workstream_id);
        let rows = tree(&path, all, lead_ws.as_deref());
        let collapsed = self.state.collapsed_projects.contains(&path);
        let current =
            self.route.project_path() == Some(path.as_str()) && self.route.item().is_none();
        let key: SharedString = format!("projects:{path}").into();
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
        let head = head_frame(key.clone())
            .group(row_group.clone())
            .typed(Type::Body)
            .when_else(
                current,
                |el| {
                    el.bg(t.accent.opacity(0.15)).child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(zpx(3.0))
                            .bg(t.accent),
                    )
                },
                |el| el.hover(move |s| s.bg(t.edge.opacity(0.5))),
            )
            .on_click(cx.listener({
                let path = path.clone();
                move |this, _, _, cx| {
                    this.go(Route::project(&path), cx);
                    cx.emit(NavEvent::ProjectClicked(path.clone()));
                }
            }))
            .child(
                div()
                    .id(SharedString::from(format!("projects-toggle:{path}")))
                    .flex_none()
                    .ml(zpx(4.0))
                    .h(zpx(20.0))
                    .w(zpx(16.0))
                    .rounded(zpx(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(t.ink_dim)
                    .hover(move |s| s.text_color(t.ink))
                    .when(!rows.is_empty(), |el| {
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .py(zpx(8.0))
                    .pl(zpx(6.0))
                    .pr(zpx(10.0))
                    .text_color(t.ink)
                    .font_weight(if current {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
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
                            .child(project.mapped_name.clone()),
                    )
                    .when(!project.exists_on_disk, |el| {
                        el.child(div().flex_none().size(zpx(6.0)).rounded_full().bg(t.warn))
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .px(zpx(6.0))
                    .typed(Type::Ui)
                    .tabular()
                    .text_color(t.ink_dim.opacity(0.6))
                    .group_hover(row_group.clone(), |s| s.invisible())
                    .child(rows.len().to_string()),
            )
            .child(tracked(
                add_id.clone(),
                div()
                    .id(add_id)
                    .absolute()
                    .right(zpx(4.0))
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
        // The project's `mb-0.5` falls after its workstreams.
        let gap = || div().h(zpx(2.0)).into_any_element();
        let mut out = vec![tracked(key.clone(), anchor(key, head, cx)).into_any_element()];
        if collapsed {
            out.push(gap());
            return out;
        }
        let hidden_parent = |w: &WorkstreamView, state: &crate::state::HostState| {
            let mut p = w
                .item
                .parent_workstream_id
                .clone()
                .filter(|p| lead_ws.as_ref() != Some(p));
            let mut seen = vec![w.item.id.clone()];
            while let Some(id) = p {
                if state.collapsed_parents.contains(&id) {
                    return true;
                }
                if seen.contains(&id) {
                    return false;
                }
                seen.push(id.clone());
                p = all
                    .iter()
                    .find(|o| o.item.id == id)
                    .and_then(|o| o.item.parent_workstream_id.clone())
                    .filter(|p| lead_ws.as_ref() != Some(p));
            }
            false
        };
        for (depth, w) in &rows {
            if hidden_parent(w, &self.state) {
                continue;
            }
            out.push(self.render_workstream_row(*depth, w, &rows, nav.clone(), cx));
        }
        out.push(gap());
        out
    }

    fn render_workstream_row(
        &mut self,
        depth: usize,
        w: &WorkstreamView,
        rows: &[(usize, &WorkstreamView)],
        nav: gpui::Entity<Navigation>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = w.item.id.clone();
        let key = format!("workstreams:{id}");
        let active = self.route.item() == Some(id.as_str());
        let children = rows
            .iter()
            .filter(|(_, c)| c.item.parent_workstream_id.as_deref() == Some(id.as_str()))
            .count();
        let collapsed = self.state.collapsed_parents.contains(&id);
        let pinned = self.state.pins.contains(&id);
        let archiving = self.archiving.contains(&id);
        let toggle = (children > 0).then(|| {
            let id = id.clone();
            div()
                .id(SharedString::from(format!("workstreams-toggle:{id}")))
                .absolute()
                .top(zpx(8.0))
                .left(zpx(22.0 + 16.0 * depth as f32))
                .h(zpx(20.0))
                .w(zpx(16.0))
                .rounded(zpx(4.0))
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.ink_dim)
                .hover(move |s| s.text_color(t.ink))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if !this.state.collapsed_parents.remove(&id) {
                        this.state.collapsed_parents.insert(id.clone());
                    }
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
        });
        let el = div()
            .id(SharedString::from(key.clone()))
            .relative()
            .h(Tier::Standard.height())
            .rounded(zpx(8.0))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .pl(zpx(40.0 + 16.0 * depth as f32))
            .pr(zpx(8.0))
            .typed(Type::Body)
            .when_else(
                active,
                |el| {
                    el.text_color(t.ink).bg(t.accent_soft).child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(zpx(3.0))
                            .bg(t.accent),
                    )
                },
                |el| {
                    el.cursor_pointer()
                        .text_color(t.ink_dim)
                        .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                },
            )
            .when(archiving, |el| el.opacity(0.5))
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _, _, cx| this.open_workstream(&id, cx)
            }))
            .child(if archiving {
                Navigation::archiving_mark(format!("archiving:{id}"), &t)
            } else {
                self.row_dot(&id, format!("workstreams-dot:{id}"), &t, cx)
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(w.item.title.clone()),
            )
            .when(collapsed && children > 0, |el| {
                el.child(
                    div()
                        .flex_none()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim.opacity(0.7))
                        .child(children.to_string()),
                )
            })
            .child(location_icon(w, t))
            .children(git_chip_view(t, w))
            .context_menu({
                let id = id.clone();
                let title = w.item.title.clone();
                let broken = w.git.exists && w.git.thoughts == LinkStatus::Broken;
                // `isFolderWorkstream`: a folder has no PR to attach.
                let (folder, pr) = (
                    w.item.worktree_mode == WorktreeMode::Folder,
                    w.item.pr_number,
                );
                move |menu, window, _| {
                    let (open, pin, rename, archive) =
                        (nav.clone(), nav.clone(), nav.clone(), nav.clone());
                    let (i1, i2, i3, i4) = (id.clone(), id.clone(), id.clone(), id.clone());
                    let (title, repaired) = (title.clone(), title.clone());
                    let menu = sized_menu(menu, window);
                    menu.item(menu_item("menu:open", "Open").on_click(move |_, _, cx| {
                        open.update(cx, |n, cx| n.open_workstream(&i1, cx))
                    }))
                    .item(
                        menu_item(
                            "menu:pin",
                            if pinned {
                                "Unpin workstream"
                            } else {
                                "Pin workstream"
                            },
                        )
                        .on_click(move |_, _, cx| pin.update(cx, |n, cx| n.toggle_pin(&i2, cx))),
                    )
                    .item(menu_item("menu:rename", "Rename workstream…").on_click(
                        move |_, window, cx| {
                            rename.update(cx, |n, cx| n.rename_dialog(&i3, &title, window, cx))
                        },
                    ))
                    .map(|menu| pr_items(menu, &nav, &id, pr, !folder))
                    .when(broken, |menu| {
                        menu.item(workstreams::repair_item(nav.clone(), id.clone(), repaired))
                    })
                    .item(
                        danger_menu_item("menu:archive", "Archive workstream…").on_click(
                            move |_, window, cx| {
                                archive.update(cx, |n, cx| n.archive_dialog(&i4, window, cx))
                            },
                        ),
                    )
                }
            });
        div()
            .relative()
            .child(tracked(key, el))
            .children(toggle)
            .into_any_element()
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use gpui::{canvas, point, px, size, Pixels, Render};

    struct Panel(Rc<Cell<Pixels>>);

    impl Render for Panel {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let seen = self.0.clone();
            div()
                .id("rows")
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(
                    head_frame("head".into())
                        .child(div().py(px(8.)).child("producer"))
                        .child(
                            canvas(
                                move |bounds, _, _| seen.set(bounds.size.height),
                                |_, _: (), _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        ),
                )
                .children((0..30).map(|_| div().relative().child(div().h(px(36.)))))
        }
    }

    #[gpui::test]
    fn a_project_header_keeps_its_height_when_the_rows_overflow(cx: &mut gpui::TestAppContext) {
        let height = Rc::new(Cell::new(px(-1.)));
        let (panel, cx) = cx.add_window_view(|_, _| Panel(height.clone()));
        cx.draw(point(px(0.), px(0.)), size(px(240.), px(200.)), |_, _| {
            div().size_full().child(panel)
        });
        assert!(
            height.get() >= px(16.),
            "the header collapsed to {:?}",
            height.get()
        );
    }
}
