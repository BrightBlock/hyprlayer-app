//! `LibraryNav` and `ProjectPicker`: New thought, the project scope, the smart, type and status
//! boxes, and the pinned and busiest projects.

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    anchored, div, AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window,
};
use gpui_component::input::Input;
use gpui_component::Sizable as _;
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::model::{Group, BOXES};
use super::page::{Anchor, LibraryPage, Popup, Target};
use super::{anchor_point, probe, scroll_area, spine};
use crate::features::search::fuzzy;
use crate::keymap::format_chord;

const PROJECT_ROWS: usize = 5;

/// `ScopeProject`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScopeProject {
    pub name: String,
    pub label: String,
    pub count: u32,
}

/// `RepoAvatar`'s letter tile; a GitHub owner's picture needs an image fetch GPUI doesn't do yet.
pub(super) fn repo_tile(name: &str, size: f32, t: Tokens) -> impl IntoElement {
    let letter = name
        .trim()
        .chars()
        .next()
        .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());
    div()
        .flex_none()
        .size(zpx(size))
        .rounded(zpx(4.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(t.edge)
        .text_size(zpx((size * 0.5).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink_dim)
        .child(letter)
}

/// `NavRow`: a compact row with the spine when active.
#[allow(clippy::too_many_arguments)]
fn nav_row(
    id: impl Into<SharedString>,
    active: bool,
    leading: AnyElement,
    label: String,
    badge: Option<AnyElement>,
    trailing: Option<AnyElement>,
    t: Tokens,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let id: SharedString = id.into();
    // The nav scrolls rather than squeezing its rows (CSS's min-height: auto).
    row(id, Tier::Compact, cx)
        .flex_none()
        .w_full()
        .gap(zpx(8.0))
        .typed(Type::Ui)
        .map(|el| {
            if active {
                el.bg(t.accent_soft)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(spine(t))
            } else {
                el.text_color(t.ink_2)
            }
        })
        .child(leading)
        .child(div().min_w_0().truncate().child(label))
        .children(badge)
        .children(trailing.map(|el| {
            div()
                .ml_auto()
                .flex_none()
                .typed(Type::Meta)
                .text_color(t.ink_4)
                .child(el)
        }))
}

fn count(n: impl ToString) -> AnyElement {
    div().child(n.to_string()).into_any_element()
}

/// The way back to every project's thoughts: always while scoped, since a scope's counts can't
/// tell whether thoughts sit outside it (in no project at all, say); unscoped, once any exists.
fn show_scope_all(unscoped: bool, total: u32) -> bool {
    !unscoped || total > 0
}

/// `GroupLabel`.
fn group_label(
    id: &str,
    label: &'static str,
    trailing: Option<AnyElement>,
    t: Tokens,
) -> AnyElement {
    tracked_with(
        || format!("library-group:{id}"),
        div()
            .relative()
            .flex_none()
            .h(zpx(32.0))
            .flex()
            .items_end()
            .justify_between()
            .gap(zpx(8.0))
            .px(zpx(10.0))
            .pb(zpx(4.0))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink_dim)
                    .child(label),
            )
            .children(trailing),
    )
    .into_any_element()
}

impl LibraryPage {
    /// Every project with docs, busiest first (`counts.projects`).
    pub(super) fn all_projects(&self, cx: &App) -> Vec<ScopeProject> {
        self.counts(cx)
            .map(|c| {
                c.projects
                    .iter()
                    .map(|p| ScopeProject {
                        name: p.name.clone(),
                        label: self.project_label(&p.name, cx),
                        count: p.count,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn scope_project(&self, name: &str, all: &[ScopeProject], cx: &App) -> ScopeProject {
        all.iter()
            .find(|p| p.name == name)
            .cloned()
            .unwrap_or_else(|| ScopeProject {
                name: name.to_string(),
                label: self.project_label(name, cx),
                count: 0,
            })
    }

    /// Pins first, then the busiest; the scoped one always shows so its row can carry the spine.
    pub(super) fn nav_projects(&self, cx: &App) -> Vec<ScopeProject> {
        let all = self.all_projects(cx);
        let pinned: Vec<ScopeProject> = self
            .memory
            .pinned
            .iter()
            .map(|name| self.scope_project(name, &all, cx))
            .collect();
        let busiest = all
            .iter()
            .filter(|p| !self.memory.pinned.contains(&p.name))
            .take(PROJECT_ROWS.saturating_sub(pinned.len()))
            .cloned();
        let rows: Vec<ScopeProject> = pinned.into_iter().chain(busiest).collect();
        let current = self
            .search
            .project
            .as_ref()
            .filter(|name| !rows.iter().any(|p| &p.name == *name))
            .map(|name| self.scope_project(name, &all, cx));
        rows.into_iter().chain(current).collect()
    }

    /// `setProject` closes the doc, so unsaved changes ask first, as `useBlocker` does.
    pub(super) fn set_project(
        &mut self,
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dirty(cx) && name != self.search.project {
            self.ask(Target::Project(name), window, cx)
        } else {
            self.update(cx, |s| s.project = name)
        }
    }

    fn toggle_pin(&mut self, name: &str, cx: &mut Context<Self>) {
        let pinned = &mut self.memory.pinned;
        match pinned.iter().position(|p| p == name) {
            Some(i) => {
                pinned.remove(i);
            }
            None => pinned.push(name.to_string()),
        }
        self.persist(cx);
        cx.notify();
    }

    /// The picker's rows: `None` is All projects, shown only while the query is empty.
    fn picker_options(&self, cx: &App) -> (Vec<Option<ScopeProject>>, usize, usize) {
        let query = self.picker_input.read(cx).value().to_string();
        let all = self.all_projects(cx);
        let mut scored: Vec<(f64, ScopeProject)> = all
            .iter()
            .filter_map(|p| fuzzy(&query, &p.label).map(|s| (s, p.clone())))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let matches = scored.len();
        let rows = query
            .is_empty()
            .then_some(None)
            .into_iter()
            .chain(scored.into_iter().map(|(_, p)| Some(p)))
            .collect();
        (rows, matches, all.len())
    }

    pub(super) fn picker_dump(&self, cx: &App) -> Value {
        let (options, matches, total) = self.picker_options(cx);
        json!({
            "query": self.picker_input.read(cx).value().to_string(),
            "active": self.picker_active,
            "matches": matches,
            "total": total,
            "options": options.iter().map(|o| o.as_ref().map(|p| p.name.clone())).collect::<Vec<_>>(),
        })
    }

    fn picker_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (options, _, _) = self.picker_options(cx);
        if options.is_empty() {
            return;
        }
        let n = options.len();
        let at = self.picker_active.min(n - 1);
        let key = e.keystroke.key.as_str();
        let modified = e.keystroke.modifiers.platform || e.keystroke.modifiers.control;
        match key {
            "down" => self.picker_active = (at + 1) % n,
            "up" => self.picker_active = (at + n - 1) % n,
            "enter" if modified => {
                if let Some(p) = &options[at] {
                    self.toggle_pin(&p.name.clone(), cx);
                }
            }
            "enter" => {
                let name = options[at].as_ref().map(|p| p.name.clone());
                self.set_project(name, window, cx);
                self.close(cx);
            }
            "escape" => self.close(cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn render_nav(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let counts = self.counts(cx).cloned();
        let active_box = self.search.library_box();
        let all = self.all_projects(cx);
        let current = self
            .search
            .project
            .as_ref()
            .map(|name| self.scope_project(name, &all, cx));
        let new_thought = tracked(
            "library-new",
            div()
                .id("library-new")
                .relative()
                .flex_none()
                .mt(zpx(2.0))
                .mb(zpx(8.0))
                .h(zpx(32.0))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(zpx(8.0))
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.accent)
                .bg(t.accent)
                .text_color(t.accent_ink)
                .typed(Type::Ui)
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .hover(move |s| s.bg(t.accent_hover))
                .on_click(cx.listener(|this, _, window, cx| this.new_doc(window, cx)))
                .child(icon(Key::Edit, Size::Xs))
                .child("New thought"),
        );
        let scope = tracked(
            "library-scope",
            div()
                .id("library-scope")
                .relative()
                .flex_none()
                .mb(zpx(8.0))
                .h(zpx(32.0))
                .w_full()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .px(zpx(10.0))
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow(elevation::sm(cx))
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.5)))
                .child(probe(&self.anchors, "scope", 1.0))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open(Popup::Picker(Anchor::Scope), window, cx)
                }))
                .child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Folder, Size::Sm)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child(
                            current
                                .as_ref()
                                .map_or_else(|| "All projects".to_string(), |p| p.label.clone()),
                        ),
                )
                .when_some(counts.as_ref().filter(|_| current.is_none()), |el, c| {
                    el.child(
                        div()
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child(c.projects.len().to_string()),
                    )
                })
                .child(
                    div()
                        .text_color(t.ink_4)
                        .child(icon(Key::ChevronDown, Size::Xs)),
                ),
        );
        let boxes = |group: Group, cx: &mut Context<Self>| -> Vec<AnyElement> {
            BOXES
                .iter()
                .filter(|b| b.group == group)
                .map(|b| {
                    let id = format!("library-box:{}", b.key);
                    let leading = div()
                        .when(b.key == "new", |el| el.text_color(t.info))
                        .child(icon(b.icon, Size::Sm))
                        .into_any_element();
                    let n = counts.as_ref().map(|c| count(b.count(c)));
                    let key = b.key;
                    tracked(
                        id.clone(),
                        nav_row(
                            id,
                            active_box.key == key,
                            leading,
                            b.label.into(),
                            None,
                            n,
                            t,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update(cx, |s| s.boxed = (key != "all").then(|| key.to_string()))
                        })),
                    )
                    .into_any_element()
                })
                .collect()
        };
        let smart = boxes(Group::Smart, cx);
        let types = boxes(Group::Types, cx);
        let statuses = boxes(Group::Status, cx);
        let find = tracked(
            "library-find-project",
            div()
                .id("library-find-project")
                .relative()
                .size(zpx(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .text_color(t.ink_4)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                .child(probe(&self.anchors, "find", 0.0))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open(Popup::Picker(Anchor::Find), window, cx)
                }))
                .child(icon(Key::Search, Size::Xs)),
        )
        .into_any_element();
        let projects: Vec<AnyElement> = self
            .nav_projects(cx)
            .into_iter()
            .map(|p| {
                let id = format!("library-project:{}", p.name);
                let pinned = self.memory.pinned.contains(&p.name);
                let active = self.search.project.as_ref() == Some(&p.name);
                let name = p.name.clone();
                let badge = pinned.then(|| {
                    div()
                        .flex_none()
                        .text_color(t.ink_4)
                        .child(icon(Key::Star, Size::Xs))
                        .into_any_element()
                });
                tracked(
                    id.clone(),
                    nav_row(
                        id,
                        active,
                        repo_tile(&p.label, 14.0, t).into_any_element(),
                        p.label.clone(),
                        badge,
                        Some(count(p.count)),
                        t,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_project(Some(name.clone()), window, cx)
                    })),
                )
                .into_any_element()
            })
            .collect();
        let unscoped = self.search.project.is_none();
        let total = counts.as_ref().map_or(0, |c| c.total);
        let scope_all = show_scope_all(unscoped, total).then(|| {
            tracked(
                "library-scope-all",
                nav_row(
                    "library-scope-all",
                    unscoped,
                    icon(Key::Layers, Size::Sm).into_any_element(),
                    "All projects".into(),
                    None,
                    unscoped.then(|| count(total)),
                    t,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.set_project(None, window, cx))),
            )
        });
        let all_row = (!all.is_empty()).then(|| {
            tracked(
                "library-all-projects",
                nav_row(
                    "library-all-projects",
                    false,
                    icon(Key::More, Size::Sm).into_any_element(),
                    format!("All {} projects", all.len()),
                    None,
                    Some(icon(Key::ChevronRight, Size::Xs).into_any_element()),
                    t,
                    cx,
                )
                .text_color(t.ink_dim)
                .child(probe(&self.anchors, "all", 0.0))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open(Popup::Picker(Anchor::All), window, cx)
                })),
            )
        });
        let report = self.gutter(0, cx);
        let content = div()
            .id("library-nav-scroll")
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.nav_scroll)
            .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
            .px(zpx(8.0))
            .py(zpx(10.0))
            .child(new_thought)
            .child(scope)
            .children(smart)
            .child(group_label("types", "Types", None, t))
            .children(types)
            .child(group_label("status", "Status", None, t))
            .children(statuses)
            .child(group_label("projects", "Projects", Some(find), t))
            .children(scope_all)
            .children(projects)
            .children(all_row)
            .children(self.render_picker(window, cx));
        scroll_area(content, &self.nav_scroll, self.gutters[0], report, t).into_any_element()
    }

    fn render_picker(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Popup::Picker(anchor) = self.popup else {
            return None;
        };
        let key = match anchor {
            Anchor::Scope => "scope",
            Anchor::Find => "find",
            Anchor::All => "all",
        };
        let at = anchor_point(&self.anchors, key, false)?;
        let t = tokens(cx);
        let (options, matches, total) = self.picker_options(cx);
        let query = self.picker_input.read(cx).value().to_string();
        let active = self.picker_active.min(options.len().saturating_sub(1));
        let current = self.search.project.clone();
        let typing = self
            .picker_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let rows: Vec<AnyElement> = options
            .into_iter()
            .enumerate()
            .map(|(i, opt)| {
                let is_active = i == active;
                let is_current = match &opt {
                    Some(p) => current.as_ref() == Some(&p.name),
                    None => current.is_none(),
                };
                let id = format!(
                    "library-picker:{}",
                    opt.as_ref().map_or("all", |p| p.name.as_str())
                );
                let name = opt.as_ref().map(|p| p.name.clone());
                let pinned = opt
                    .as_ref()
                    .is_some_and(|p| self.memory.pinned.contains(&p.name));
                let leading = match &opt {
                    Some(p) => repo_tile(&p.label, 14.0, t).into_any_element(),
                    None => div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Folder, Size::Sm))
                        .into_any_element(),
                };
                let label = match &opt {
                    Some(p) => highlighted(&p.label, &query, t),
                    None => div().child("All projects").into_any_element(),
                };
                let pin = opt.as_ref().map(|p| {
                    let name = p.name.clone();
                    div()
                        .id(SharedString::from(format!("library-picker:{}:pin", p.name)))
                        .absolute()
                        .right(zpx(6.0))
                        .top(zpx(4.0))
                        .size(zpx(20.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(zpx(4.0))
                        .text_color(if pinned { t.ink_dim } else { t.ink_4 })
                        .when(!pinned, |el| el.opacity(0.0))
                        .group_hover("library-picker-row", |s| s.opacity(1.0))
                        .hover(move |s| s.bg(t.edge.opacity(0.7)).text_color(t.ink))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_pin(&name, cx);
                            cx.stop_propagation();
                        }))
                        .child(icon(Key::Star, Size::Xs))
                });
                tracked(
                    id.clone(),
                    div()
                        .relative()
                        .group("library-picker-row")
                        .child(
                            row(SharedString::from(id), Tier::Compact, cx)
                                .w_full()
                                .gap(zpx(8.0))
                                .pl(zpx(10.0))
                                .pr(zpx(if opt.is_some() { 32.0 } else { 10.0 }))
                                .typed(Type::Ui)
                                .text_color(if is_current { t.ink } else { t.ink_2 })
                                .when(is_current, |el| el.font_weight(FontWeight::SEMIBOLD))
                                .when(is_active, |el| el.bg(t.accent_soft).child(spine(t)))
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if *hovered && this.picker_active != i {
                                        this.picker_active = i;
                                        cx.notify();
                                    }
                                }))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.set_project(name.clone(), window, cx);
                                    this.close(cx);
                                }))
                                .child(leading)
                                .child(div().min_w_0().truncate().child(label))
                                .child(
                                    div()
                                        .ml_auto()
                                        .flex_none()
                                        .typed(Type::Meta)
                                        .text_color(t.ink_4)
                                        .children(opt.as_ref().map(|p| p.count.to_string())),
                                ),
                        )
                        .children(pin),
                )
                .into_any_element()
            })
            .collect();
        let mod_enter = format_chord("mod+enter", cfg!(target_os = "macos"));
        let enter = format_chord("enter", cfg!(target_os = "macos"));
        let panel = tracked(
            "library-picker",
            div()
                .id("library-picker")
                .relative()
                .w(zpx(300.0))
                .max_h(zpx(320.0))
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow(elevation::pop(cx))
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close(cx)))
                .capture_key_down(cx.listener(Self::picker_key))
                .child(
                    div()
                        .flex_none()
                        .p(zpx(10.0))
                        .border_b_1()
                        .border_color(t.edge_2)
                        .child(tracked(
                            "library-picker-input",
                            div()
                                .relative()
                                .h(zpx(28.0))
                                .flex()
                                .items_center()
                                .gap(zpx(6.0))
                                .px(zpx(8.0))
                                .rounded(zpx(3.0))
                                .border_1()
                                .border_color(if typing { t.info } else { t.edge })
                                .child(
                                    div()
                                        .text_color(if typing { t.ink } else { t.ink_4 })
                                        .child(icon(Key::Search, Size::Xs)),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&self.picker_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .small()
                                            .p_0()
                                            .typed(Type::Ui),
                                    ),
                                ),
                        )),
                )
                .child(
                    div()
                        .flex_none()
                        .px(zpx(12.0))
                        .pb(zpx(4.0))
                        .pt(zpx(10.0))
                        .typed(Type::UiSm)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink_dim)
                        .child(format!("Matches · {matches} of {total}")),
                )
                .child(
                    div()
                        .id("library-picker-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px(zpx(6.0))
                        .pb(zpx(6.0))
                        .children(rows),
                )
                .child(tracked(
                    "library-picker-footer",
                    div()
                        .relative()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .px(zpx(12.0))
                        .py(zpx(8.0))
                        .border_t_1()
                        .border_color(t.edge_2)
                        .bg(t.panel_2)
                        .typed(Type::UiSm)
                        .text_color(t.ink_4)
                        .child(hint(&enter, "scope to project", t))
                        .child(hint(&mod_enter, "pin", t)),
                )),
        );
        Some(
            hyprlayer_ui::popover::layer(
                hyprlayer_ui::popover::Layer::Page,
                anchored()
                    .position(at)
                    .snap_to_window_with_margin(gpui::px(8.0))
                    .child(panel),
            )
            .into_any_element(),
        )
    }
}

/// A `Kbd` chip and what it does.
pub(super) fn hint(chord: &str, label: &'static str, t: Tokens) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .child(kbd(chord, t))
        .child(label)
}

/// `Kbd`.
pub(super) fn kbd(chord: &str, t: Tokens) -> impl IntoElement {
    hyprlayer_ui::kbd::kbd(chord.to_string(), &t).font_weight(FontWeight::MEDIUM)
}

/// `Highlighted`: the letters `fuzzy` matched, bold.
fn highlighted(text: &str, query: &str, t: Tokens) -> AnyElement {
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    let hits = query
        .to_lowercase()
        .chars()
        .try_fold((Vec::new(), 0usize), |(mut hits, from), ch| {
            let at = (from..lower.len()).find(|&i| lower[i] == ch)?;
            hits.push(at);
            Some((hits, at + 1))
        })
        .map(|(hits, _)| hits)
        .unwrap_or_default();
    let runs = text
        .chars()
        .enumerate()
        .fold(Vec::<(bool, String)>::new(), |mut runs, (i, c)| {
            let bold = hits.contains(&i);
            match runs.last_mut() {
                Some((b, s)) if *b == bold => s.push(c),
                _ => runs.push((bold, c.to_string())),
            }
            runs
        });
    div()
        .flex()
        .children(runs.into_iter().map(|(bold, s)| {
            div()
                .when(bold, |el| {
                    el.font_weight(FontWeight::BOLD).text_color(t.ink)
                })
                .child(s)
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::show_scope_all;

    /// A thought in no project counts on Home but in no project's row, so a scoped Library must
    /// still lead back to it.
    #[test]
    fn all_projects_shows_while_scoped_or_once_any_thought_exists() {
        assert!(show_scope_all(false, 0));
        assert!(show_scope_all(true, 1));
        assert!(!show_scope_all(true, 0));
    }
}
