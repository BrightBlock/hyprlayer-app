//! The sidebar (`Root.tsx`'s rail and project panel) and Open Project.

#[cfg(test)]
use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, list, AnyElement, App, AppContext as _, Context, Div, Entity, FontWeight, Hsla, Image,
    ImageFormat, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    ParentElement as _, Render, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::repos::RepoPathStatus;
use hyprlayer_core::runtime::avatars::{github_owner, AvatarFormat};
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::worktree::thoughts_links::LinkStatus;
use hyprlayer_models::{LeadView, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::dot;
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
use crate::list::changed_span;
use crate::navigation::{Drawer, NavEvent, Navigation, Route};
use crate::query::{fetch, Query};
use crate::services::Services;

pub(crate) mod add;
pub mod browse;
pub mod path;
pub(crate) mod remove;
pub(crate) mod settings;

pub use add::Mode;

pub const RAIL_W: f32 = 48.0;

type RepoAvatar = Entity<Query<String, Option<Arc<Image>>>>;

/// Decoded on the io thread so render never turns bytes into an image.
async fn read_avatar(
    client: Arc<RpcClient>,
    owner: String,
) -> Result<Option<Arc<Image>>, WireError> {
    if !client.server_features().repo_avatars {
        return Ok(None);
    }
    // server-compat: gated on repo_avatars
    let Some(found) = client.get_repo_avatar(owner, AVATAR_PX).await? else {
        return Ok(None);
    };
    let Ok(bytes) = B64.decode(&found.data) else {
        return Ok(None);
    };
    let format = match found.format {
        AvatarFormat::Png => ImageFormat::Png,
        AvatarFormat::Jpeg => ImageFormat::Jpeg,
        AvatarFormat::Gif => ImageFormat::Gif,
        AvatarFormat::Webp => ImageFormat::Webp,
    };
    Ok(Some(Arc::new(Image::from_bytes(format, bytes))))
}

/// Shell state the sidebar reflects; synced from `Navigation` without reading `Navigation` in `new()`.
#[derive(Clone, PartialEq)]
pub(crate) struct SidebarProps {
    pub route: Route,
    pub sidebar_width: Option<f32>,
    pub compact: bool,
    pub drawer_open: bool,
    pub sidebar_collapsed: bool,
    pub setup_required: bool,
    pub pins: Vec<String>,
    pub pins_collapsed: bool,
    pub collapsed_projects: BTreeSet<String>,
    pub collapsed_parents: BTreeSet<String>,
    pub archiving: BTreeSet<String>,
    pub tab_activity_rev: u64,
    pub tabs_rev: u64,
}

impl Default for SidebarProps {
    fn default() -> Self {
        Self {
            route: Route::Home,
            sidebar_width: None,
            compact: false,
            drawer_open: false,
            sidebar_collapsed: false,
            setup_required: false,
            pins: Vec::new(),
            pins_collapsed: false,
            collapsed_projects: BTreeSet::new(),
            collapsed_parents: BTreeSet::new(),
            archiving: BTreeSet::new(),
            tab_activity_rev: 0,
            tabs_rev: 0,
        }
    }
}

pub struct Sidebar {
    nav: WeakEntity<Navigation>,
    services: Services,
    leads: Entity<Query<(), Vec<LeadView>>>,
    list: ProjectsList,
    avatars: HashMap<String, (RepoAvatar, Subscription)>,
    props: SidebarProps,
    renders: u64,
    #[cfg(test)]
    last_activity: std::cell::RefCell<HashMap<String, Option<Activity>>>,
    #[cfg(test)]
    avatar_creates: usize,
    _subscriptions: Vec<Subscription>,
}

/// Narrow-window drawer host that renders only the projects panel of `Sidebar`.
pub struct SidebarDrawer {
    sidebar: Entity<Sidebar>,
    width: f32,
}

impl SidebarDrawer {
    pub fn new(sidebar: Entity<Sidebar>, width: f32) -> Self {
        Self { sidebar, width }
    }
}

impl Render for SidebarDrawer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.width;
        self.sidebar.update(cx, |s, cx| s.render_panel(width, cx))
    }
}

pub(crate) struct ProjectsList {
    state: ListState,
    keys: Vec<String>,
    #[cfg(test)]
    built_rows: Rc<Cell<usize>>,
}

impl Default for ProjectsList {
    fn default() -> Self {
        Self {
            state: ListState::new(0, ListAlignment::Top, gpui::px(200.0)),
            keys: Vec::new(),
            #[cfg(test)]
            built_rows: Rc::default(),
        }
    }
}

enum SidebarRow {
    PinsHeader {
        collapsed: bool,
    },
    Pinned {
        ws_idx: usize,
        project_idx: Option<usize>,
        last: bool,
    },
    ProjectHeader {
        project_idx: usize,
        count: usize,
        collapsed: bool,
    },
    Workstream {
        ws_idx: usize,
        depth: usize,
        children: usize,
    },
    ProjectGap,
}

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
        .w_full()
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

impl Sidebar {
    pub(crate) fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        leads: Entity<Query<(), Vec<LeadView>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&services.bootstrap, |this, _, cx| {
                this.sync_avatars(cx);
                cx.notify();
            }),
            cx.observe(&services.workstreams, |_, _, cx| cx.notify()),
            cx.observe(&services.sessions, |_, _, cx| cx.notify()),
            cx.observe(&services.ptys, |_, _, cx| cx.notify()),
            cx.observe(&services.settings, |_, _, cx| cx.notify()),
            cx.observe(&leads, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            nav,
            services,
            leads,
            list: ProjectsList::default(),
            avatars: HashMap::new(),
            props: SidebarProps::default(),
            renders: 0,
            #[cfg(test)]
            last_activity: std::cell::RefCell::new(HashMap::new()),
            #[cfg(test)]
            avatar_creates: 0,
            _subscriptions: subscriptions,
        };
        this.sync_avatars(cx);
        this
    }

    pub(crate) fn sync(&mut self, props: SidebarProps, cx: &mut Context<Self>) {
        if self.props != props {
            self.props = props;
            cx.notify();
        }
    }

    pub fn renders(&self) -> u64 {
        self.renders
    }

    #[cfg(test)]
    pub(crate) fn last_rendered_activity(&self, workstream: &str) -> Option<Activity> {
        self.last_activity
            .borrow()
            .get(workstream)
            .copied()
            .flatten()
    }

    fn projects<'a>(&self, cx: &'a App) -> Option<&'a [ProjectView]> {
        self.services
            .bootstrap
            .read(cx)
            .last()
            .map(|b| b.projects.as_slice())
    }

    fn lead_for(&self, project: &str, cx: &App) -> Option<LeadView> {
        crate::features::lead::lead_for(&self.leads, project, cx)
    }

    /// Ensures one avatar query exists per GitHub owner in the bootstrapped project list.
    fn sync_avatars(&mut self, cx: &mut Context<Self>) {
        let owners: Vec<String> = self
            .projects(cx)
            .into_iter()
            .flatten()
            .filter_map(|p| github_owner(p.origin_url.as_deref()?))
            .collect();
        self.avatars.retain(|owner, _| owners.contains(owner));
        for owner in owners {
            if self.avatars.contains_key(&owner) {
                continue;
            }
            let (connection, io) = (self.services.connection.clone(), self.services.io.clone());
            let read = fetch(|c: Arc<RpcClient>, owner: String| read_avatar(c, owner));
            let query = cx.new(|cx| Query::new(owner.clone(), &[], read, connection, io, cx));
            let observed = cx.observe(&query, |_, _, cx| cx.notify());
            self.avatars.insert(owner, (query, observed));
            #[cfg(test)]
            {
                self.avatar_creates += 1;
            }
        }
    }

    /// A project's owner avatar, read once per owner however many rows show it.
    fn avatar_of(&self, project: Option<&ProjectView>, cx: &App) -> Option<Arc<Image>> {
        let owner = github_owner(project?.origin_url.as_deref()?)?;
        self.avatars
            .get(&owner)?
            .0
            .read(cx)
            .last()
            .cloned()
            .flatten()
    }

    fn row_dot(&self, workstream: &str, key: String, t: &Tokens, cx: &App) -> AnyElement {
        let activity = self
            .nav
            .upgrade()
            .and_then(|n| n.read(cx).row_activity(workstream, cx));
        #[cfg(test)]
        self.last_activity
            .borrow_mut()
            .insert(workstream.to_string(), activity);
        let fill = activity_fill(activity, t);
        dot::pulsing(key, 6.0, fill, activity.is_some_and(Activity::running))
    }

    pub(crate) fn render_panel(&mut self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let nav = self.nav.clone();
        let projects = self.projects(cx).map(<[_]>::to_vec);
        let all = self
            .services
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
                        .on_click({
                            let nav = nav.clone();
                            move |_, window, cx| {
                                let _ = nav.update(cx, |this, cx| {
                                    this.add_project(Mode::Clone, None, window, cx)
                                });
                            }
                        })
                        .child(icon(Key::Add, Size::Sm)),
                    cx,
                ),
            ));
        let body: AnyElement = match projects {
            None => div()
                .id("projects-rows")
                .flex_1()
                .min_h_0()
                .px(zpx(8.0))
                .pt(zpx(8.0))
                .flex()
                .flex_col()
                .child(self.empty(t, "Loading…", Type::Ui))
                .into_any_element(),
            Some(p) if p.is_empty() && self.props.setup_required => div()
                .id("projects-rows")
                .flex_1()
                .min_h_0()
                .px(zpx(8.0))
                .pt(zpx(8.0))
                .flex()
                .flex_col()
                .child(self.setup_link(t))
                .into_any_element(),
            Some(p) if p.is_empty() => div()
                .id("projects-rows")
                .flex_1()
                .min_h_0()
                .px(zpx(8.0))
                .pt(zpx(8.0))
                .flex()
                .flex_col()
                .child(self.empty(t, "No projects mapped yet.", Type::Body))
                .into_any_element(),
            Some(projects) => {
                let (rows, keys) = self.build_sidebar_rows(&projects, &all, cx);
                if let Some((range, count)) = changed_span(&self.list.keys, &keys) {
                    self.list.state.splice(range, count);
                    self.list.keys = keys;
                }
                let rows = Rc::new(rows);
                let projects = Rc::new(projects);
                let all = Rc::new(all);
                let sidebar_entity = cx.entity();
                #[cfg(test)]
                let built = self.list.built_rows.clone();
                list(self.list.state.clone(), move |ix, _window, cx| {
                    let Some(row) = rows.get(ix) else {
                        return div().into_any_element();
                    };
                    #[cfg(test)]
                    built.set(built.get() + 1);
                    sidebar_entity.update(cx, |this, cx| {
                        this.render_sidebar_row(row, &projects, &all, cx)
                    })
                })
                .w_full()
                .flex_1()
                .min_h_0()
                .px(zpx(8.0))
                .pt(zpx(8.0))
                .into_any_element()
            }
        };
        tracked(
            "projects",
            div()
                .id("projects")
                .relative()
                .w(zpx(width))
                .h_full()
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
    fn setup_link(&self, t: Tokens) -> AnyElement {
        let nav = self.nav.clone();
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
                    .on_click(move |_, _, cx| {
                        let _ = nav.update(cx, |_, cx| cx.emit(NavEvent::OpenSetup));
                    })
                    .child("Setup required."),
            ))
            .into_any_element()
    }

    fn build_sidebar_rows(
        &self,
        projects: &[ProjectView],
        all: &[WorkstreamView],
        cx: &App,
    ) -> (Vec<SidebarRow>, Vec<String>) {
        let mut rows = Vec::new();
        let mut keys = Vec::new();
        let ws_by_id: HashMap<&str, usize> = all
            .iter()
            .enumerate()
            .map(|(i, w)| (w.item.id.as_str(), i))
            .collect();
        let proj_by_path: HashMap<&str, usize> = projects
            .iter()
            .enumerate()
            .map(|(i, p)| (p.path.as_str(), i))
            .collect();

        let pinned: Vec<usize> = self
            .props
            .pins
            .iter()
            .filter_map(|id| ws_by_id.get(id.as_str()).copied())
            .collect();
        if !pinned.is_empty() {
            let collapsed = self.props.pins_collapsed;
            keys.push(format!("pins-head:{collapsed}"));
            rows.push(SidebarRow::PinsHeader { collapsed });
            if !collapsed {
                let last_ix = pinned.len() - 1;
                for (i, ws_idx) in pinned.into_iter().enumerate() {
                    let w = &all[ws_idx];
                    let project_idx = proj_by_path.get(w.item.project_path.as_str()).copied();
                    let last = i == last_ix;
                    keys.push(format!("pin:{}:{last}", w.item.id));
                    rows.push(SidebarRow::Pinned {
                        ws_idx,
                        project_idx,
                        last,
                    });
                }
            }
        }

        for (project_idx, project) in projects.iter().enumerate() {
            let path = project.path.as_str();
            let lead_ws = self.lead_for(path, cx).and_then(|l| l.workstream_id);
            let ordered = tree(path, all, lead_ws.as_deref());
            let collapsed = self.props.collapsed_projects.contains(path);
            keys.push(format!("proj:{path}:{collapsed}"));
            rows.push(SidebarRow::ProjectHeader {
                project_idx,
                count: ordered.len(),
                collapsed,
            });
            if !collapsed {
                let mut child_counts: HashMap<&str, usize> = HashMap::new();
                for (_, w) in &ordered {
                    if let Some(p) = w.item.parent_workstream_id.as_deref() {
                        *child_counts.entry(p).or_default() += 1;
                    }
                }
                let hidden_parent = |w: &WorkstreamView| {
                    let mut p = w
                        .item
                        .parent_workstream_id
                        .as_deref()
                        .filter(|p| lead_ws.as_deref() != Some(*p));
                    let mut seen = vec![w.item.id.as_str()];
                    while let Some(id) = p {
                        if self.props.collapsed_parents.contains(id) {
                            return true;
                        }
                        if seen.contains(&id) {
                            return false;
                        }
                        seen.push(id);
                        p = ws_by_id
                            .get(id)
                            .and_then(|&idx| all[idx].item.parent_workstream_id.as_deref())
                            .filter(|p| lead_ws.as_deref() != Some(*p));
                    }
                    false
                };
                for (depth, w) in &ordered {
                    if hidden_parent(w) {
                        continue;
                    }
                    if let Some(&ws_idx) = ws_by_id.get(w.item.id.as_str()) {
                        let children = child_counts.get(w.item.id.as_str()).copied().unwrap_or(0);
                        keys.push(format!("ws:{}:{depth}", w.item.id));
                        rows.push(SidebarRow::Workstream {
                            ws_idx,
                            depth: *depth,
                            children,
                        });
                    }
                }
            }
            keys.push(format!("gap:{path}"));
            rows.push(SidebarRow::ProjectGap);
        }
        (rows, keys)
    }

    fn render_sidebar_row(
        &mut self,
        row: &SidebarRow,
        projects: &[ProjectView],
        all: &[WorkstreamView],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        match *row {
            SidebarRow::PinsHeader { collapsed } => {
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
                        this.props.pins_collapsed = !this.props.pins_collapsed;
                        let collapsed = this.props.pins_collapsed;
                        let _ = this.nav.update(cx, |n, _| {
                            n.state.pins_collapsed = collapsed;
                            n.save();
                        });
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
                if collapsed {
                    div()
                        .w_full()
                        .mb(zpx(4.0))
                        .pb(zpx(6.0))
                        .border_b_1()
                        .border_color(t.edge.opacity(0.6))
                        .child(header)
                        .into_any_element()
                } else {
                    header.into_any_element()
                }
            }
            SidebarRow::Pinned {
                ws_idx,
                project_idx,
                last,
            } => {
                let Some(w) = all.get(ws_idx) else {
                    return div().into_any_element();
                };
                let project = project_idx.and_then(|i| projects.get(i));
                let picture = self.avatar_of(project, cx);
                let project_name = project.map(|p| p.mapped_name.clone()).unwrap_or_default();
                let id = w.item.id.clone();
                let active = self.props.route.item() == Some(id.as_str());
                let dot = self.row_dot(&id, format!("pins-dot:{id}"), &t, cx);
                let key = format!("pins:{id}");
                let nav = self.nav.clone();
                let el = tracked(
                    key.clone(),
                    div()
                        .id(SharedString::from(key))
                        .relative()
                        .w_full()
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
                        .on_click(move |_, _, cx| {
                            let _ = nav.update(cx, |this, cx| this.open_workstream(&id, cx));
                        })
                        .child(dot)
                        .child(avatar(
                            &project_name,
                            picture,
                            16.0,
                            4.0,
                            "pin",
                            &w.item.id,
                            t,
                        ))
                        .child(
                            div()
                                .flex_none()
                                .max_w(zpx(96.0))
                                .truncate()
                                .text_color(t.ink_dim.opacity(0.7))
                                .child(project_name),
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
                );
                if last {
                    div()
                        .w_full()
                        .mb(zpx(4.0))
                        .pb(zpx(6.0))
                        .border_b_1()
                        .border_color(t.edge.opacity(0.6))
                        .child(el)
                        .into_any_element()
                } else {
                    el.into_any_element()
                }
            }
            SidebarRow::ProjectHeader {
                project_idx,
                count,
                collapsed,
            } => {
                let Some(project) = projects.get(project_idx) else {
                    return div().into_any_element();
                };
                self.render_project_header(project, count, collapsed, cx)
            }
            SidebarRow::Workstream {
                ws_idx,
                depth,
                children,
            } => {
                let Some(w) = all.get(ws_idx) else {
                    return div().into_any_element();
                };
                self.render_workstream_row(depth, w, children, cx)
            }
            SidebarRow::ProjectGap => div().h(zpx(2.0)).into_any_element(),
        }
    }

    fn render_project_header(
        &mut self,
        project: &ProjectView,
        count: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let path = project.path.clone();
        let picture = self.avatar_of(Some(project), cx);
        let current = self.props.route.project_path() == Some(path.as_str())
            && self.props.route.item().is_none();
        let key: SharedString = format!("projects:{path}").into();
        let toggle = {
            let path = path.clone();
            cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                let inserted = if !this.props.collapsed_projects.remove(&path) {
                    this.props.collapsed_projects.insert(path.clone());
                    true
                } else {
                    false
                };
                let path = path.clone();
                let _ = this.nav.update(cx, |n, _| {
                    if inserted {
                        n.state.collapsed_projects.insert(path);
                    } else {
                        n.state.collapsed_projects.remove(&path);
                    }
                    n.save();
                });
                cx.notify();
            })
        };
        let nav = self.nav.clone();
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
            .on_click({
                let (nav, path) = (nav.clone(), path.clone());
                move |_, _, cx| {
                    let _ = nav.update(cx, |this, cx| {
                        this.go(Route::project(&path), cx);
                        cx.emit(NavEvent::ProjectClicked(path.clone()));
                    });
                }
            })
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
                    .when(count > 0, |el| {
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
                    .child(count.to_string()),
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
                    .on_click({
                        let (nav, path) = (nav.clone(), path.clone());
                        move |_, window, cx| {
                            cx.stop_propagation();
                            let _ = nav.update(cx, |this, cx| {
                                this.go(Route::project(&path), cx);
                                this.new_workstream(window, cx);
                            });
                        }
                    })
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
                        let _ = open.update(cx, |n, cx| n.go(Route::project(&p1), cx));
                    }))
                    .item(
                        menu_item("menu:new-workstream", "New workstream…").on_click(
                            move |_, window, cx| {
                                let _ = new.update(cx, |n, cx| {
                                    n.go(Route::project(&p2), cx);
                                    n.new_workstream(window, cx)
                                });
                            },
                        ),
                    )
                    .item(
                        menu_item("menu:project-settings", "Project settings…").on_click(
                            move |_, window, cx| {
                                let _ = settings
                                    .update(cx, |n, cx| n.project_settings(&p3, window, cx));
                            },
                        ),
                    )
                    .item(
                        danger_menu_item("menu:remove-project", "Remove project…").on_click(
                            move |_, window, cx| {
                                let _ = remove
                                    .update(cx, |n, cx| n.remove_project_dialog(&p4, window, cx));
                            },
                        ),
                    )
            });
        tracked(key.clone(), anchor(key, head, cx))
            .w_full()
            .into_any_element()
    }

    fn render_workstream_row(
        &mut self,
        depth: usize,
        w: &WorkstreamView,
        children: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = w.item.id.clone();
        let key = format!("workstreams:{id}");
        let active = self.props.route.item() == Some(id.as_str());
        let collapsed = self.props.collapsed_parents.contains(&id);
        let pinned = self.props.pins.contains(&id);
        let archiving = self.props.archiving.contains(&id);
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
                    let inserted = if !this.props.collapsed_parents.remove(&id) {
                        this.props.collapsed_parents.insert(id.clone());
                        true
                    } else {
                        false
                    };
                    let id = id.clone();
                    let _ = this.nav.update(cx, |n, _| {
                        if inserted {
                            n.state.collapsed_parents.insert(id);
                        } else {
                            n.state.collapsed_parents.remove(&id);
                        }
                        n.save();
                    });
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
        let nav = self.nav.clone();
        let el = div()
            .id(SharedString::from(key.clone()))
            .relative()
            .w_full()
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
            .on_click({
                let (nav, id) = (nav.clone(), id.clone());
                move |_, _, cx| {
                    let _ = nav.update(cx, |this, cx| this.open_workstream(&id, cx));
                }
            })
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
                    let Some(nav_entity) = nav.upgrade() else {
                        return sized_menu(menu, window);
                    };
                    let (open, pin, rename, archive) = (
                        nav_entity.clone(),
                        nav_entity.clone(),
                        nav_entity.clone(),
                        nav_entity.clone(),
                    );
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
                    .map(|menu| pr_items(menu, &nav_entity, &id, pr, !folder))
                    .when(broken, |menu| {
                        menu.item(workstreams::repair_item(
                            nav_entity.clone(),
                            id.clone(),
                            repaired,
                        ))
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
            .w_full()
            .child(tracked(key, el.w_full()))
            .children(toggle)
            .into_any_element()
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let t = tokens(cx);
        let nav = self.nav.clone();
        let (library, on_project) = (
            self.props.route == Route::Library,
            self.props.route.project_path().is_some(),
        );
        let multiplexed = self
            .services
            .settings
            .read(cx)
            .view()
            .is_some_and(|s| s.multiplexer.enabled);
        let (home, home_title) = match multiplexed {
            true => (
                Key::Multiplexer,
                "Home · Multiplexer mode on (Settings → CLI agents)",
            ),
            false => (Key::Home, "Home"),
        };
        let panel_shown = match self.props.compact {
            true => self.props.drawer_open,
            false => !self.props.sidebar_collapsed,
        };
        let projects_title = match (on_project, panel_shown) {
            (false, _) => "Projects",
            (true, true) => "Hide projects panel",
            (true, false) => "Show projects panel",
        };
        let rail = div()
            .w(zpx(RAIL_W))
            .h_full()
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
                        move |_, _, cx| {
                            let _ = nav.update(cx, |n, cx| n.go(Route::Home, cx));
                        }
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
                        let _ = nav.update(cx, |n, cx| {
                            if n.route.project_path().is_some() {
                                n.toggle_project_sidebar(cx);
                            } else {
                                n.state.sidebar_collapsed = false;
                                n.save();
                                let first = n.projects(cx).and_then(|p| p.first().cloned());
                                if let Some(p) = first {
                                    n.go(Route::project(&p.path), cx);
                                    // Compact, the panel is a drawer, so the button opens that.
                                    if n.compact() && n.route.project_path().is_some() {
                                        n.set_drawer(Some(Drawer::Project));
                                    }
                                }
                            }
                        });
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
                        let _ = nav.update(cx, |n, cx| {
                            let to = if n.route == Route::Library {
                                Route::Home
                            } else {
                                Route::Library
                            };
                            n.go(to, cx)
                        });
                    }
                },
            ));
        let panel = self.props.sidebar_width.map(|w| self.render_panel(w, cx));
        div().size_full().flex().child(rail).children(panel)
    }
}

impl Navigation {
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
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use super::*;
    use gpui::{point, px, size, Entity, Render};
    use hyprlayer_client::client::RpcClient;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_ui::theme;
    use hyprlayer_ui::track::Tracker;
    use serde_json::json;

    use crate::connection::Connection;
    use crate::events::Topic;
    use crate::io::Io;
    use crate::query::{fetch, Query};
    use crate::services::Services;

    struct EmptyRoot;
    impl Render for EmptyRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct ProjectsHost(Entity<Navigation>);
    impl Render for ProjectsHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let props = self.0.read(cx).sidebar_props();
            let sidebar = self.0.read(cx).sidebar.clone();
            let panel = sidebar.update(cx, |s, cx| {
                s.sync(props, cx);
                s.render_panel(240., cx)
            });
            div().size_full().flex().child(panel)
        }
    }

    fn sample_project(path: &str, name: &str) -> ProjectView {
        serde_json::from_value(json!({
            "path": path,
            "mapped_name": name,
            "thoughts_project": name,
            "profile": null,
            "backend_kind": "git",
            "exists_on_disk": true,
            "origin_url": null,
            "source": "disk",
        }))
        .expect("project view json")
    }

    fn sample_workstreams(project_path: &str, n: usize) -> Vec<WorkstreamView> {
        (0..n)
            .map(|i| {
                serde_json::from_value(json!({
                    "item": {
                        "id": format!("ws-{i:03}"),
                        "projectPath": project_path,
                        "title": format!("Workstream {i}"),
                        "slug": format!("workstream-{i:03}"),
                        "branch": format!("feat/ws-{i:03}"),
                        "worktreePath": format!("/tmp/wt/{i:03}"),
                        "baseBranch": "main",
                        "worktreeMode": "isolated",
                        "stage": "implement",
                        "status": "active",
                        "prNumber": null,
                        "createdAt": 1_760_000_000_000.0,
                        "updatedAt": 1_760_000_000_000.0,
                        "archivedAt": null,
                    },
                    "git": {
                        "exists": true,
                        "branch": format!("feat/ws-{i:03}"),
                        "dirty": 0,
                        "additions": 0,
                        "deletions": 0,
                        "untracked": 0,
                        "base": { "ahead": 0, "behind": 0 },
                        "upstream": null,
                        "unpushed": 0,
                        "thoughts": "ok",
                        "unreadable": null,
                    },
                    "seed": null,
                    "setup_refused": null,
                }))
                .expect("workstream view json")
            })
            .collect()
    }

    fn setup_sidebar(
        projects_data: Vec<ProjectView>,
        workstreams_data: Vec<WorkstreamView>,
        cx: &mut gpui::TestAppContext,
    ) -> (
        Entity<Navigation>,
        Entity<ProjectsHost>,
        &mut gpui::VisualTestContext,
    ) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hl-projects-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config =
            crate::config::Config::new("test".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (_, vcx) = cx.add_window_view(|_, _| EmptyRoot);
        let (nav, host) = vcx.update(|window, cx| {
            let host_id = config.target.profile_id();
            let store = crate::state::ClientState::load(&paths.config, &host_id, io.clone());
            let updates = {
                let (cfg, memory, io) = (config.updates.clone(), store.updates(), io.clone());
                cx.new(|cx| crate::update::Updates::new(cfg, &paths, memory, io, cx))
            };
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let bootstrap = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[Topic::Bootstrap],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(
                    hyprlayer_core::runtime::projects::BootstrapResult {
                        config: hyprlayer_core::runtime::projects::ConfigSummary::Ready {
                            path: "/tmp/config.json".into(),
                            user: "tester".into(),
                            backend_kind: "git".into(),
                            configured: true,
                        },
                        projects: projects_data,
                        binaries: Vec::new(),
                        settings: hyprlayer_core::settings::AppSettings::default(),
                        default_repos_root: "/tmp".into(),
                    },
                    cx,
                );
                q
            });
            let workstreams = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[Topic::Workstreams],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_all_workstreams().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(workstreams_data, cx);
                q
            });
            let sessions = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[Topic::ActiveSessions],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(Vec::new(), cx);
                q
            });
            let ptys = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[Topic::PtyAgents],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_pty_agents(None).await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(Vec::new(), cx);
                q
            });
            let settings = cx.new(|cx| {
                crate::settings_store::Settings::new(
                    bootstrap.clone(),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let services = Services::new(
                connection.clone(),
                io.clone(),
                bootstrap,
                workstreams.clone(),
                sessions.clone(),
                ptys,
                settings,
            );
            let nav = cx.new(|cx| {
                Navigation::new(services, workstreams, sessions, store, updates, window, cx)
            });
            let host = cx.new(|_| ProjectsHost(nav.clone()));
            (nav, host)
        });
        (nav, host, vcx)
    }

    #[gpui::test]
    fn a_project_header_keeps_its_height_when_the_rows_overflow(cx: &mut gpui::TestAppContext) {
        let project_path = "/tmp/producer";
        let (_nav, host, cx) = setup_sidebar(
            vec![sample_project(project_path, "producer")],
            sample_workstreams(project_path, 30),
            cx,
        );
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), size(px(240.), px(200.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });
        let bounds = cx
            .update(|_, cx| Tracker::find(cx, "projects:/tmp/producer"))
            .expect("project header must be tracked in the virtualized sidebar");
        assert!(
            bounds.size.height >= px(16.),
            "the header collapsed to {:?}",
            bounds.size.height
        );
    }

    #[gpui::test]
    fn projects_list_virtualizes_500_sidebar_rows(cx: &mut gpui::TestAppContext) {
        let project_path = "/tmp/producer";
        let (nav, host, cx) = setup_sidebar(
            vec![sample_project(project_path, "producer")],
            sample_workstreams(project_path, 500),
            cx,
        );
        cx.update(|_, cx| Tracker::clear(cx));
        let sidebar = nav.read_with(cx, |n, _| n.sidebar.clone());
        sidebar.update(cx, |s, _| s.list.built_rows.set(0));
        cx.draw(point(px(0.), px(0.)), size(px(240.), px(600.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });

        let built = sidebar.read_with(cx, |s, _| s.list.built_rows.get());
        assert!(
            built > 0 && built < 40,
            "expected only visible + overdraw rows for 500 sidebar rows, got {built}"
        );
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "projects:/tmp/producer").is_some());
            assert!(Tracker::find(cx, "workstreams:ws-000").is_some());
            assert!(Tracker::find(cx, "workstreams:ws-499").is_none());
        });
    }

    fn sample_pty_agent(
        workstream_id: &str,
        terminal_id: &str,
        engine_id: &str,
    ) -> hyprlayer_models::PtyAgent {
        hyprlayer_models::PtyAgent {
            terminal_id: terminal_id.into(),
            workstream_id: workstream_id.into(),
            engine_id: engine_id.into(),
            state: hyprlayer_models::PtyAgentState::Working,
            hooked: true,
            title: Some(format!("{engine_id} agent")),
            provider_session_id: None,
            activity: None,
            last_reply: None,
            last_reply_stale: false,
            spawned_by: None,
            status: Default::default(),
        }
    }

    #[gpui::test]
    fn clicking_workstream_and_pty_agent_tabs_does_not_reenter_navigation(
        cx: &mut gpui::TestAppContext,
    ) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hl-projects-click-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config =
            crate::config::Config::new("test".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let project_path = "/tmp/producer";
        let projects_data = vec![sample_project(project_path, "producer")];
        let workstreams_data = sample_workstreams(project_path, 2);
        let pty_agents = vec![
            sample_pty_agent("ws-000", "term-agy", "antigravity"),
            sample_pty_agent("ws-000", "term-claude", "claude-code"),
        ];
        cx.update(crate::shell::init);
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| theme::install(look.mode, look.tokens, cx));

        let mut nav_slot = None;
        let (_, vcx) = cx.add_window_view(|window, cx| {
            let host_id = config.target.profile_id();
            let store = crate::state::ClientState::load(&paths.config, &host_id, io.clone());
            let updates = {
                let (cfg, memory, io) = (config.updates.clone(), store.updates(), io.clone());
                cx.new(|cx| crate::update::Updates::new(cfg, &paths, memory, io, cx))
            };
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let bootstrap = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[Topic::Bootstrap],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(
                    hyprlayer_core::runtime::projects::BootstrapResult {
                        config: hyprlayer_core::runtime::projects::ConfigSummary::Ready {
                            path: "/tmp/config.json".into(),
                            user: "tester".into(),
                            backend_kind: "git".into(),
                            configured: true,
                        },
                        projects: projects_data,
                        binaries: Vec::new(),
                        settings: hyprlayer_core::settings::AppSettings::default(),
                        default_repos_root: "/tmp".into(),
                    },
                    cx,
                );
                q
            });
            let workstreams = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[Topic::Workstreams],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_all_workstreams().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(workstreams_data, cx);
                q
            });
            let sessions = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[Topic::ActiveSessions],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(Vec::new(), cx);
                q
            });
            let ptys = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[Topic::PtyAgents],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_pty_agents(None).await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(pty_agents, cx);
                q
            });
            let settings = cx.new(|cx| {
                crate::settings_store::Settings::new(
                    bootstrap.clone(),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let services = Services::new(
                connection.clone(),
                io.clone(),
                bootstrap,
                workstreams.clone(),
                sessions.clone(),
                ptys,
                settings,
            );
            cx.set_global(services.clone());
            let nav = cx.new(|cx| {
                Navigation::new(services, workstreams, sessions, store, updates, window, cx)
            });
            crate::features::session_extras::register(
                connection.clone(),
                io.clone(),
                nav.downgrade(),
                cx,
            );
            crate::features::terminal::register(connection, io, cx);
            nav.update(cx, |n, cx| {
                let tabs = n.tabs("ws-000");
                tabs.append(crate::features::terminal::attached_tab(
                    "term-agy",
                    "antigravity agent".into(),
                ));
                tabs.append(crate::features::terminal::attached_tab(
                    "term-claude",
                    "claude-code agent".into(),
                ));
                n.go(Route::project(project_path), cx);
            });
            nav_slot = Some(nav.clone());
            gpui_component::Root::new(nav, window, cx)
        });
        let nav = nav_slot.expect("nav created");

        let draw = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|window, cx| {
                Tracker::clear(cx);
                let _ = window.draw(cx);
            });
            vcx.run_until_parked();
        };
        let click_tracked = |vcx: &mut gpui::VisualTestContext, id: &str| {
            let bounds = vcx
                .update(|_, cx| Tracker::find(cx, id))
                .unwrap_or_else(|| panic!("expected tracked element {id}"));
            let center = bounds.center();
            vcx.simulate_mouse_move(center, None, gpui::Modifiers::default());
            vcx.simulate_mouse_down(center, gpui::MouseButton::Left, gpui::Modifiers::default());
            vcx.simulate_mouse_up(center, gpui::MouseButton::Left, gpui::Modifiers::default());
            vcx.run_until_parked();
        };

        draw(vcx);

        // Click the workstream row in the virtualized sidebar.
        click_tracked(vcx, "workstreams:ws-000");
        draw(vcx);

        assert_eq!(
            nav.read_with(vcx, |n, _| n.route.item().map(str::to_string)),
            Some("ws-000".to_string())
        );
        assert!(
            nav.read_with(vcx, |n, cx| {
                n.changes
                    .as_ref()
                    .is_some_and(|c| c.read(cx).workstream == "ws-000")
            }),
            "selecting ws-000 must build its ChangesPanel"
        );

        // Click each PTY agent tab (antigravity and claude-code) in the tab strip.
        let tab_ids: Vec<(u32, u32)> = nav.read_with(vcx, |n, _| {
            let tabs = n.state.tabs.get("ws-000").expect("ws-000 tabs");
            let pane = tabs.focused;
            tabs.in_pane(pane)
                .into_iter()
                .map(|t| (pane, t.id))
                .collect()
        });
        assert!(tab_ids.len() >= 2, "expected both PTY agent tabs");
        for (pane, id) in tab_ids {
            click_tracked(vcx, &format!("tab:{pane}:{id}"));
            draw(vcx);
            let active = nav.read_with(vcx, |n, _| {
                n.state
                    .tabs
                    .get("ws-000")
                    .and_then(|t| t.active_tab())
                    .map(|t| t.id)
            });
            assert_eq!(active, Some(id));
        }

        // Switching to another workstream from the sidebar rebuilds ChangesPanel cleanly.
        click_tracked(vcx, "workstreams:ws-001");
        draw(vcx);
        assert_eq!(
            nav.read_with(vcx, |n, _| n.route.item().map(str::to_string)),
            Some("ws-001".to_string())
        );
        assert!(
            nav.read_with(vcx, |n, cx| {
                n.changes
                    .as_ref()
                    .is_some_and(|c| c.read(cx).workstream == "ws-001")
            }),
            "selecting ws-001 must build its ChangesPanel"
        );
    }

    #[gpui::test]
    fn sidebar_rows_fill_list_width(cx: &mut gpui::TestAppContext) {
        let project_path = "/tmp/producer";
        let other_path = "/tmp/other";
        let (nav, host, cx) = setup_sidebar(
            vec![
                sample_project(project_path, "producer"),
                sample_project(other_path, "other"),
            ],
            sample_workstreams(project_path, 3),
            cx,
        );
        nav.update(cx, |n, cx| {
            n.state.pins.push("ws-000".into());
            n.state.pins.push("ws-001".into());
            n.go(Route::project(project_path), cx);
        });
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), size(px(280.), px(480.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });
        let (panel, selected_header, other_header, add_btn, workstream, pinned_first, pinned_last) =
            cx.update(|_, cx| {
                (
                    Tracker::find(cx, "projects").expect("projects panel"),
                    Tracker::find(cx, "projects:/tmp/producer").expect("selected project header"),
                    Tracker::find(cx, "projects:/tmp/other").expect("other project header"),
                    Tracker::find(cx, "projects-new:/tmp/producer").expect("project add button"),
                    Tracker::find(cx, "workstreams:ws-000").expect("workstream row"),
                    Tracker::find(cx, "pins:ws-000").expect("first pinned row"),
                    Tracker::find(cx, "pins:ws-001").expect("last pinned row"),
                )
            });
        // Panel has px(8) horizontal padding on the list (16px total).
        let expected = panel.size.width - px(16.0);
        for (name, bounds) in [
            ("selected project header", selected_header),
            ("other project header", other_header),
            ("workstream row", workstream),
            ("first pinned row", pinned_first),
            ("last pinned row", pinned_last),
        ] {
            assert!(
                (bounds.size.width - expected).abs() < px(1.0),
                "{name} width {:?} did not fill sidebar list width {:?}",
                bounds.size.width,
                expected
            );
        }
        // `projects-new` sits at right(4px) inside `head_frame`, proving the highlighted frame
        // itself (not only an outer wrapper) spans the full list width.
        let expected_add_right = selected_header.right() - px(4.0);
        assert!(
            (add_btn.right() - expected_add_right).abs() < px(1.0),
            "head_frame right edge shrunk: add button right {:?}, expected {:?}",
            add_btn.right(),
            expected_add_right
        );

        // Also check a selected workstream row spans full width.
        nav.update(cx, |n, cx| n.open_workstream("ws-000", cx));
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), size(px(280.), px(480.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });
        let selected_ws = cx
            .update(|_, cx| Tracker::find(cx, "workstreams:ws-000"))
            .expect("selected workstream row");
        assert!(
            (selected_ws.size.width - expected).abs() < px(1.0),
            "selected workstream row width {:?} did not fill sidebar list width {:?}",
            selected_ws.size.width,
            expected
        );
    }

    #[gpui::test]
    fn sidebar_avatar_queries_created_on_bootstrap_not_render(cx: &mut gpui::TestAppContext) {
        let mut p1 = sample_project("/tmp/alpha", "alpha");
        p1.origin_url = Some("git@github.com:acme/alpha.git".into());
        let mut p2 = sample_project("/tmp/beta", "beta");
        p2.origin_url = Some("https://github.com/acme/beta.git".into());

        let (nav, host, cx) = setup_sidebar(vec![p1.clone(), p2.clone()], Vec::new(), cx);
        let sidebar = nav.read_with(cx, |n, _| n.sidebar.clone());

        // Single owner "acme" created once in Sidebar::new before any render.
        assert_eq!(sidebar.read_with(cx, |s, _| s.avatar_creates), 1);
        assert_eq!(sidebar.read_with(cx, |s, _| s.avatars.len()), 1);

        for _ in 0..4 {
            cx.draw(point(px(0.), px(0.)), size(px(280.), px(480.)), |_, _| {
                div().size_full().flex().child(host.clone())
            });
        }
        assert_eq!(
            sidebar.read_with(cx, |s, _| s.avatar_creates),
            1,
            "rendering Sidebar must not create avatar queries"
        );

        // Adding a project with a second GitHub owner creates its query in the bootstrap observer.
        let mut p3 = sample_project("/tmp/gamma", "gamma");
        p3.origin_url = Some("https://github.com/other-org/gamma.git".into());
        let bootstrap = nav.read_with(cx, |n, _| n.services.bootstrap.clone());
        bootstrap.update(cx, |q, cx| {
            let mut next = q.last().cloned().expect("seeded bootstrap");
            next.projects.push(p3);
            q.seed(next, cx);
        });
        assert_eq!(sidebar.read_with(cx, |s, _| s.avatar_creates), 2);
        assert_eq!(sidebar.read_with(cx, |s, _| s.avatars.len()), 2);

        for _ in 0..4 {
            cx.draw(point(px(0.), px(0.)), size(px(280.), px(480.)), |_, _| {
                div().size_full().flex().child(host.clone())
            });
        }
        assert_eq!(sidebar.read_with(cx, |s, _| s.avatar_creates), 2);
    }
}
