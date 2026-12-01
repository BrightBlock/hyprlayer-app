//! The sidebar (`Root.tsx`'s rail and project panel), the home page, and Open Project.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use hyprlayer_core::repos::RepoPathStatus;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_models::WorktreeMode;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{danger_menu_item, menu_item, sized_menu, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::navigation::{Navigation, Route};

const RAIL_W: f32 = 48.0;
const PANEL_W: f32 = 268.0;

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

/// The project's views in `listAllWorkstreams` order, children under their parent, depth-first.
fn tree<'a>(project: &str, all: &'a [WorkstreamView]) -> Vec<(usize, &'a WorkstreamView)> {
    let mine: Vec<&WorkstreamView> = all
        .iter()
        .filter(|w| w.item.project_path == project)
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

fn mode_icon(mode: WorktreeMode) -> Key {
    match mode {
        WorktreeMode::Inplace | WorktreeMode::Folder => Key::Folder,
        _ => Key::Branch,
    }
}

fn rail_button(
    id: &'static str,
    key: Key,
    active: bool,
    t: Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    tracked(
        id,
        div()
            .id(id)
            .relative()
            .size(zpx(32.0))
            .rounded(zpx(10.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_color(if active { t.ink } else { t.ink_dim })
            .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
            .when(active, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(zpx(-8.0))
                        .top(zpx(8.0))
                        .w(zpx(3.0))
                        .h(zpx(16.0))
                        .rounded(zpx(2.0))
                        .bg(t.ink),
                )
            })
            .on_click(move |_, window, cx| on_click(window, cx))
            .child(icon(key, Size::Rail)),
    )
}

fn count(t: Tokens, n: usize) -> impl IntoElement {
    div()
        .typed(Type::Meta)
        .text_color(t.ink_4)
        .child(n.to_string())
}

fn chip(t: Tokens, (text, token): (String, Type), color: Hsla) -> impl IntoElement {
    div()
        .flex_none()
        .typed(token)
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .px(zpx(4.0))
        .rounded(zpx(3.0))
        .bg(t.panel_2)
        .child(text)
}

impl Navigation {
    pub fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let nav = cx.entity();
        let (home, library, on_project) = (
            self.route == Route::Home,
            self.route == Route::Library,
            self.route.project_path().is_some(),
        );
        let rail = div()
            .w(zpx(RAIL_W))
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(zpx(6.0))
            .pt(zpx(8.0))
            .border_r_1()
            .border_color(t.edge)
            .bg(t.panel)
            .child(rail_button("rail-home", Key::Home, home, t, {
                let nav = nav.clone();
                move |_, cx| nav.update(cx, |n, cx| n.go(Route::Home, cx))
            }))
            .child(rail_button("rail-projects", Key::Folder, on_project, t, {
                let nav = nav.clone();
                move |_, cx| {
                    nav.update(cx, |n, cx| {
                        if n.route.project_path().is_some() {
                            n.state.sidebar_collapsed = !n.state.sidebar_collapsed;
                            n.save();
                            cx.notify();
                        } else {
                            n.state.sidebar_collapsed = false;
                            let first = n.projects.read(cx).last().and_then(|p| p.first().cloned());
                            if let Some(p) = first {
                                n.go(Route::project(&p.path), cx);
                            }
                        }
                    })
                }
            }))
            .child(rail_button("rail-library", Key::Library, library, t, {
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
            }));
        let panel = (!self.state.sidebar_collapsed
            && !matches!(self.route, Route::Library | Route::Settings))
        .then(|| self.render_panel(cx));
        div().flex_none().flex().child(rail).children(panel)
    }

    fn render_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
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
            .h(zpx(36.0))
            .px(zpx(12.0))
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
                    .rounded(zpx(3.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(t.ink_dim)
                    .hover(move |s| s.bg(t.edge.opacity(0.6)))
                    .on_click(cx.listener(|this, _, window, cx| this.open_project(window, cx)))
                    .child(icon(Key::Add, Size::Sm)),
            ));
        let mut body = div()
            .id("projects-rows")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(zpx(6.0))
            .pb(zpx(8.0))
            .flex()
            .flex_col();
        match projects {
            None => body = body.child(self.empty(t, "Loading…", Type::Ui)),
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
                .w(zpx(PANEL_W))
                .flex_none()
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(t.edge)
                .bg(t.panel)
                .child(header)
                .child(body),
        )
        .into_any_element()
    }

    fn empty(&self, t: Tokens, text: &'static str, token: Type) -> AnyElement {
        div()
            .px(zpx(8.0))
            .py(zpx(6.0))
            .typed(token)
            .text_color(t.ink_4)
            .child(text)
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
        let mut out = vec![div()
            .id("pins-header")
            .h(zpx(28.0))
            .px(zpx(6.0))
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .cursor_pointer()
            .typed(Type::Label)
            .text_color(t.ink_dim)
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
            .child("PINNED")
            .into_any_element()];
        if collapsed {
            return out;
        }
        for w in pinned {
            let id = w.item.id.clone();
            let project = projects
                .iter()
                .find(|p| p.path == w.item.project_path)
                .map(|p| p.mapped_name.clone())
                .unwrap_or_default();
            let active = self.route.item() == Some(id.as_str());
            let key = format!("pins:{id}");
            out.push(
                tracked(
                    key.clone(),
                    div()
                        .id(SharedString::from(key))
                        .relative()
                        .h(zpx(32.0))
                        .px(zpx(10.0))
                        .rounded(zpx(6.0))
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .cursor_pointer()
                        .typed(Type::Body)
                        .when(active, |el| el.bg(t.accent.opacity(0.15)))
                        .hover(move |s| s.bg(t.edge.opacity(0.5)))
                        .on_click(cx.listener(move |this, _, _, cx| this.open_workstream(&id, cx)))
                        .child(div().text_color(t.ink_dim).child(format!("{project} ›")))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(w.item.title.clone()),
                        ),
                )
                .into_any_element(),
            );
        }
        out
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
        let lead_ws = self.lead_for(&path, cx).and_then(|l| l.workstream_id);
        let rows: Vec<(usize, &WorkstreamView)> = tree(&path, all)
            .into_iter()
            .filter(|(_, w)| lead_ws.as_deref() != Some(w.item.id.as_str()))
            .collect();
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
        let head = row(SharedString::from(key.clone()), Tier::Standard, cx)
            .gap(zpx(6.0))
            .typed(Type::Body)
            .when(current, |el| {
                el.bg(t.accent.opacity(0.15)).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(zpx(3.0))
                        .bg(t.accent),
                )
            })
            .on_click(cx.listener({
                let path = path.clone();
                move |this, _, _, cx| this.go(Route::project(&path), cx)
            }))
            .child(
                div()
                    .id(SharedString::from(format!("projects-toggle:{path}")))
                    .w(zpx(14.0))
                    .text_color(t.ink_4)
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
                    .truncate()
                    .font_weight(if current {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .child(project.mapped_name.clone()),
            )
            .when(!project.exists_on_disk, |el| {
                el.child(div().size(zpx(6.0)).rounded_full().bg(t.warn))
            })
            .child(
                div()
                    .typed(Type::Ui)
                    .tabular()
                    .text_color(t.ink_4)
                    .child(rows.len().to_string()),
            )
            .context_menu(move |menu, _, _| {
                let (open, new) = (menu_nav.clone(), menu_nav.clone());
                let (p1, p2) = (menu_path.clone(), menu_path.clone());
                menu.item(PopupMenuItem::new("Open").on_click(move |_, _, cx| {
                    open.update(cx, |n, cx| n.go(Route::project(&p1), cx))
                }))
                .item(
                    PopupMenuItem::new("New workstream…").on_click(move |_, window, cx| {
                        new.update(cx, |n, cx| {
                            n.go(Route::project(&p2), cx);
                            n.new_workstream(window, cx)
                        })
                    }),
                )
            });
        let mut out = vec![tracked(key, head).into_any_element()];
        if collapsed {
            return out;
        }
        let hidden_parent = |w: &WorkstreamView, state: &crate::state::HostState| {
            let mut p = w.item.parent_workstream_id.clone();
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
                    .and_then(|o| o.item.parent_workstream_id.clone());
            }
            false
        };
        for (depth, w) in &rows {
            if hidden_parent(w, &self.state) {
                continue;
            }
            out.push(self.render_workstream_row(*depth, w, &rows, nav.clone(), cx));
        }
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
        let needs_you = self.needs_you(&id, cx);
        let el = row(SharedString::from(key.clone()), Tier::Standard, cx)
            .pl(zpx(40.0 + 16.0 * depth as f32))
            .gap(zpx(6.0))
            .typed(Type::Body)
            .when(active, |el| {
                el.bg(t.accent.opacity(0.15)).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(zpx(3.0))
                        .bg(t.accent),
                )
            })
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _, _, cx| this.open_workstream(&id, cx)
            }))
            .child(div().size(zpx(6.0)).rounded_full().bg(if needs_you {
                t.warn
            } else {
                t.ink_4.opacity(0.5)
            }))
            .when(children > 0, |el| {
                let id = id.clone();
                el.child(
                    div()
                        .id(SharedString::from(format!("workstreams-toggle:{id}")))
                        .text_color(t.ink_4)
                        .on_click(cx.listener(move |this, _, _, cx| {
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
                        )),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(w.item.title.clone()),
            )
            .when(collapsed && children > 0, |el| el.child(count(t, children)))
            .child(
                div()
                    .text_color(if w.item.worktree_mode == WorktreeMode::Inplace {
                        t.ink_4
                    } else {
                        t.ink_dim
                    })
                    .child(icon(mode_icon(w.item.worktree_mode), Size::Xs)),
            )
            .children(git_chip_typed(w).map(|c| chip(t, c, t.ink_dim)))
            .context_menu({
                let id = id.clone();
                let title = w.item.title.clone();
                // `isFolderWorkstream`: a folder has no PR to attach.
                let (folder, pr) = (
                    w.item.worktree_mode == WorktreeMode::Folder,
                    w.item.pr_number,
                );
                move |menu, window, _| {
                    let (open, pin, rename, archive) =
                        (nav.clone(), nav.clone(), nav.clone(), nav.clone());
                    let (i1, i2, i3, i4) = (id.clone(), id.clone(), id.clone(), id.clone());
                    let title = title.clone();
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
                    .item(
                        danger_menu_item("menu:archive", "Archive workstream…").on_click(
                            move |_, window, cx| {
                                archive.update(cx, |n, cx| n.archive_dialog(&i4, window, cx))
                            },
                        ),
                    )
                }
            });
        tracked(key, el).into_any_element()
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

    /// A session of `workstream` waits on the user.
    pub fn needs_you(&self, workstream: &str, cx: &App) -> bool {
        use hyprlayer_models::SessionState as S;
        self.sessions.read(cx).last().is_some_and(|list| {
            list.iter().any(|a| {
                a.workstream.id == workstream
                    && matches!(a.session.state, S::AwaitingPermission | S::AwaitingQuestion)
            })
        })
    }

    /// `project.open` in "disk" mode: pick a folder and import it.
    pub fn open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path = path.display().to_string();
            let _ = this.update_in(cx, |this, window, cx| this.import_project(path, window, cx));
        })
        .detach();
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
                Ok(project) => this.go(Route::project(&project.path), cx),
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }

    /// The Dashboard is G11's; until then home lists the projects.
    pub fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let projects = self.projects.read(cx).last().cloned().unwrap_or_default();
        let cards = projects.into_iter().map(|p| {
            let key = format!("home:{}", p.path);
            let path = p.path.clone();
            tracked(
                key.clone(),
                div()
                    .id(SharedString::from(key))
                    .relative()
                    .w(zpx(220.0))
                    .p(zpx(12.0))
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2))
                    .on_click(cx.listener(move |this, _, _, cx| this.go(Route::project(&path), cx)))
                    .child(div().typed(Type::Title).child(p.mapped_name.clone())),
            )
        });
        div()
            .size_full()
            .p(zpx(24.0))
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .child(div().typed(Type::H2).text_color(t.ink).child("Projects"))
            .child(div().flex().flex_wrap().gap(zpx(12.0)).children(cards))
            .into_any_element()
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
