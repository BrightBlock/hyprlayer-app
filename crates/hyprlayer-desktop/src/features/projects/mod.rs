//! The sidebar (`Root.tsx`'s rail and project panel) and Open Project.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, BoxShadow, Context, Div, Entity, FontWeight, Hsla, Image,
    ImageFormat, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    ParentElement as _, Render, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window, div, list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::repos::RepoPathStatus;
use hyprlayer_core::runtime::avatars::{AvatarFormat, github_owner};
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::worktree::thoughts_links::LinkStatus;
use hyprlayer_models::{LeadView, ProjectSource, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::dot;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::picture::picture;
use hyprlayer_ui::rows::header_height;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{
    anchor, beside_tip, danger_menu_item, menu_item, sized_menu, tip, tracked, tracked_with,
};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::connection::Status;
use crate::features::dashboard::{self, fleet::Activity};
use crate::features::session::tab::SessionTab;
use crate::features::workstreams;
use crate::list::changed_span;
use crate::navigation::{Drawer, NavEvent, Navigation, Route};
use crate::query::{Query, fetch};
use crate::services::Services;

pub(crate) mod add;
pub mod browse;
pub mod path;
pub(crate) mod remove;
pub(crate) mod settings;

pub use add::Mode;

pub use crate::navigation::drawer::RAIL as RAIL_W;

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
    /// The rail tile under the pointer, whose tooltip shows beside it.
    hovered_tile: Option<SharedString>,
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
        self.sidebar
            .update(cx, |s, cx| s.render_panel(width, false, cx))
    }
}

pub(crate) struct ProjectsList {
    state: ListState,
    keys: Vec<String>,
}

impl Default for ProjectsList {
    fn default() -> Self {
        Self {
            state: ListState::new(0, ListAlignment::Top, gpui::px(200.0)),
            keys: Vec::new(),
        }
    }
}

enum PanelRow {
    Lead,
    Workstream {
        ws_idx: usize,
        depth: usize,
        children: usize,
    },
    /// The project has no workstreams yet.
    Hint,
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

/// A rail tile's slot: the rail's full width, one tile tall, with the pill against its left edge.
const SLOT_H: f32 = 40.0;
const TILE: f32 = 40.0;
const TILE_RADIUS: f32 = 10.0;
/// The Discord-style corner where the panel box meets the rail.
pub const BOX_RADIUS: f32 = 12.0;
const PANEL_ROW_H: f32 = 32.0;

/// What a rail tile shows besides its picture.
#[derive(Clone, Copy, PartialEq)]
enum TileState {
    Rest,
    /// Something runs or failed in a project that isn't shown.
    Activity,
    Active,
}

/// A 2px ring drawn as an unblurred spread shadow, as the design's `box-shadow: 0 0 0 2px`.
fn ring(color: Hsla) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color,
        offset: gpui::point(gpui::px(0.0), gpui::px(0.0)),
        blur_radius: gpui::px(0.0),
        spread_radius: gpui::px(2.0),
        inset: false,
    }]
}

/// The pill flush to the rail's left edge, centred on the tile: 32 active, 8 for activity, 16 on
/// hover of a tile that isn't active. A hover style can't change layout, so the hover pill is laid
/// out at 16 and only shown on hover.
fn rail_pills(group: SharedString, state: TileState, t: Tokens) -> Vec<Div> {
    let pill = |height: f32| {
        div()
            .absolute()
            .left_0()
            .top(zpx((SLOT_H - height) / 2.0))
            .w(zpx(4.0))
            .h(zpx(height))
            .rounded_r(zpx(4.0))
            .bg(t.ink)
    };
    match state {
        TileState::Active => vec![pill(32.0)],
        TileState::Activity => vec![
            pill(8.0),
            pill(16.0).invisible().group_hover(group, |s| s.visible()),
        ],
        TileState::Rest => vec![pill(16.0).invisible().group_hover(group, |s| s.visible())],
    }
}

/// One rail slot: the pill, the 40px rounded-square tile, its hover ring and its tooltip. The
/// active tile has no ring: its pill marks it.
fn rail_slot<E: IntoElement>(
    id: SharedString,
    title: SharedString,
    glyph: Option<Key>,
    hover: &RailHover,
    state: TileState,
    t: Tokens,
    build: impl FnOnce(Stateful<Div>) -> E,
) -> Div {
    let group = SharedString::from(format!("rail-slot:{id}"));
    let tip = (hover.hovered.as_ref() == Some(&id)).then(|| beside_tip(glyph, title, t));
    let (sidebar, key) = (hover.sidebar.clone(), id.clone());
    let active = state == TileState::Active;
    let tile = div()
        .id(id)
        .relative()
        .size(zpx(TILE))
        .flex_none()
        .rounded(zpx(TILE_RADIUS))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(t.panel_2)
        .text_color(t.ink_dim)
        .on_hover(move |on, _, cx| {
            let _ = sidebar.update(cx, |this, cx| this.hover_tile(&key, *on, cx));
        })
        .when(!active, |el| {
            el.group_hover(group.clone(), move |s| s.shadow(ring(t.ink.opacity(0.14))))
        });
    div()
        .group(group.clone())
        .relative()
        .flex_none()
        .w(zpx(RAIL_W))
        .h(zpx(SLOT_H))
        .flex()
        .items_center()
        .justify_center()
        .children(rail_pills(group, state, t))
        .child(
            div()
                .relative()
                .flex_none()
                .size(zpx(TILE))
                .child(build(tile))
                .children(tip),
        )
}

/// What a rail slot needs for its tooltip: the hovered tile, and where to say a tile is.
#[derive(Clone)]
struct RailHover {
    hovered: Option<SharedString>,
    sidebar: WeakEntity<Sidebar>,
}

/// The needs-you count on a project tile, in the warn amber, cut out of the rail by its border.
fn needs_badge(count: usize, t: Tokens) -> Div {
    div()
        .absolute()
        .right(zpx(2.0))
        .bottom(zpx(-5.0))
        .min_w(zpx(20.0))
        .h(zpx(20.0))
        .px(zpx(4.0))
        .rounded(zpx(10.0))
        .border(zpx(3.0))
        .border_color(t.surface)
        .bg(t.warn)
        .flex()
        .items_center()
        .justify_center()
        .typed(Type::Meta)
        .font_weight(FontWeight::BOLD)
        .text_color(t.accent_ink)
        .child(count.to_string())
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
        return tracked_with(
            || format!("{kind}-avatar-letter:{key}"),
            letter_tile(name, size, radius, t),
        )
        .into_any_element();
    };
    let owned = name.to_string();
    let fallback = move || letter_tile(&owned, size, radius, t).into_any_element();
    tracked_with(
        || format!("{kind}-avatar:{key}"),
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
            hovered_tile: None,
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
        }
    }

    /// A project's owner avatar, read once per owner however many rows show it.
    /// The title strip's project: its name and its picture at `size`, the rail tile's look scaled.
    pub(crate) fn title_project(
        &self,
        path: &str,
        size: f32,
        t: Tokens,
        cx: &App,
    ) -> Option<(SharedString, AnyElement)> {
        let project = self.projects(cx)?.iter().find(|p| p.path == path)?;
        let picture = avatar(
            &project.mapped_name,
            self.avatar_of(Some(project), cx),
            size,
            (size * TILE_RADIUS / TILE).round(),
            "titlebar-project",
            &project.path,
            t,
        );
        Some((project.mapped_name.clone().into(), picture))
    }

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

    fn activity(&self, workstream: &str, cx: &App) -> Option<Activity> {
        self.nav
            .upgrade()
            .and_then(|n| n.read(cx).row_activity(workstream, cx))
    }

    /// The selected project's workstream panel. Docked, it is the left of the box the page shares,
    /// with its rounded corner against the rail; in the compact drawer it is a plain column.
    pub(crate) fn render_panel(
        &mut self,
        width: f32,
        docked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let projects = self.projects(cx).map(<[_]>::to_vec);
        // Until the first list arrives, which waits on the server.
        let waiting = match self.services.connection.read(cx).status() {
            Status::Connecting => "Connecting to the server…",
            Status::Lost { .. } | Status::Blocked { .. } => "Not connected to the server.",
            Status::Connected { .. } => "Loading…",
        };
        let all = self
            .services
            .workstreams
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let selected = self
            .props
            .route
            .project_path()
            .and_then(|path| projects.iter().flatten().find(|p| p.path == path).cloned());
        let header = self.panel_header(selected.as_ref(), cx);
        let column = |child: AnyElement| {
            div()
                .id("projects-rows")
                .flex_1()
                .min_h_0()
                .p(zpx(8.0))
                .flex()
                .flex_col()
                .child(child)
                .into_any_element()
        };
        let body: AnyElement = match (&projects, selected) {
            (None, _) => column(self.empty(t, waiting, Type::Ui)),
            (Some(p), _) if p.is_empty() && self.props.setup_required => column(self.setup_link(t)),
            (Some(p), _) if p.is_empty() => {
                column(self.empty(t, "No projects mapped yet.", Type::Body))
            }
            (Some(_), None) => column(self.empty(t, "Pick a project on the left.", Type::Body)),
            (Some(_), Some(project)) => {
                let (rows, keys) = self.build_panel_rows(&project.path, &all, cx);
                if let Some((range, count)) = changed_span(&self.list.keys, &keys) {
                    self.list.state.splice(range, count);
                    self.list.keys = keys;
                }
                let rows = Rc::new(rows);
                let project = Rc::new(project);
                let all = Rc::new(all);
                let sidebar_entity = cx.entity();
                list(self.list.state.clone(), move |ix, _window, cx| {
                    let Some(row) = rows.get(ix) else {
                        return div().into_any_element();
                    };
                    sidebar_entity.update(cx, |this, cx| {
                        div()
                            .w_full()
                            .pb(zpx(2.0))
                            .child(this.render_panel_row(row, &project, &all, cx))
                            .into_any_element()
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
                .when(docked, |el| {
                    el.border_t_1()
                        .border_l_1()
                        .border_color(t.edge)
                        .rounded_tl(zpx(BOX_RADIUS))
                })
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

    /// The 40px header: the project's name, whose ▾ opens its actions, and + for a workstream.
    fn panel_header(&self, project: Option<&ProjectView>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let row = div()
            .flex_none()
            .h(header_height())
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .pl(zpx(8.0))
            .pr(zpx(10.0))
            .border_b_1()
            .border_color(t.edge);
        let Some(project) = project else {
            return row.into_any_element();
        };
        let path = project.path.clone();
        let nav = self.nav.clone();
        let name = Button::new("projects-menu")
            .ghost()
            .h(zpx(32.0))
            .px(zpx(8.0))
            .rounded(gpui::px(6.0))
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Title)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(project.mapped_name.clone()),
                    )
                    .when(!project.exists_on_disk, |el| {
                        el.child(div().flex_none().size(zpx(6.0)).rounded_full().bg(t.warn))
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.ink_dim)
                            .child(icon(Key::ChevronDown, Size::Sm)),
                    ),
            )
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, {
                let (nav, path) = (nav.clone(), path.clone());
                move |menu, window, _| project_menu(sized_menu(menu, window), &nav, &path, false)
            });
        let add_id = SharedString::from(format!("projects-new:{path}"));
        let add = tracked(
            add_id.clone(),
            div()
                .id(add_id)
                .relative()
                .flex_none()
                .size(zpx(28.0))
                .rounded(zpx(6.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.accent_soft).text_color(t.ink))
                .tooltip(tip("New workstream"))
                .on_click(move |_, window, cx| {
                    let _ = nav.update(cx, |this, cx| this.new_workstream(window, cx));
                })
                .child(icon(Key::Add, Size::Md)),
        );
        row.child(tracked(
            "projects-menu",
            div().relative().min_w_0().child(name),
        ))
        .child(div().flex_1())
        .child(add)
        .into_any_element()
    }

    /// The Lead row, then the project's workstreams as a tree; pinned trees come first, in pin order.
    fn build_panel_rows(
        &self,
        path: &str,
        all: &[WorkstreamView],
        cx: &App,
    ) -> (Vec<PanelRow>, Vec<String>) {
        let ws_by_id: HashMap<&str, usize> = all
            .iter()
            .enumerate()
            .map(|(i, w)| (w.item.id.as_str(), i))
            .collect();
        let lead_ws = self.lead_for(path, cx).and_then(|l| l.workstream_id);
        let ordered = pinned_first(tree(path, all, lead_ws.as_deref()), &self.props.pins);
        let child_counts: HashMap<&str, usize> = ordered
            .iter()
            .filter_map(|(_, w)| w.item.parent_workstream_id.as_deref())
            .fold(HashMap::new(), |mut counts, p| {
                *counts.entry(p).or_default() += 1;
                counts
            });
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
        let workstreams = ordered
            .iter()
            .filter(|(_, w)| !hidden_parent(w))
            .filter_map(|(depth, w)| {
                let ws_idx = *ws_by_id.get(w.item.id.as_str())?;
                let children = child_counts.get(w.item.id.as_str()).copied().unwrap_or(0);
                Some((
                    format!("ws:{}:{depth}", w.item.id),
                    PanelRow::Workstream {
                        ws_idx,
                        depth: *depth,
                        children,
                    },
                ))
            });
        let workstreams: Vec<(String, PanelRow)> = workstreams.collect();
        let hint = workstreams
            .is_empty()
            .then(|| ("hint".to_string(), PanelRow::Hint));
        std::iter::once((format!("lead:{path}"), PanelRow::Lead))
            .chain(workstreams)
            .chain(hint)
            .map(|(key, row)| (row, key))
            .unzip()
    }

    fn render_panel_row(
        &mut self,
        row: &PanelRow,
        project: &ProjectView,
        all: &[WorkstreamView],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match *row {
            PanelRow::Lead => self.render_lead_row(project, cx),
            PanelRow::Hint => div()
                .mx(zpx(12.0))
                .mt(zpx(8.0))
                .typed(Type::Ui)
                .text_color(tokens(cx).ink_4)
                .child("No workstreams yet. The + above starts one.")
                .into_any_element(),
            PanelRow::Workstream {
                ws_idx,
                depth,
                children,
            } => match all.get(ws_idx) {
                Some(w) => {
                    let hidden_needs = all
                        .iter()
                        .filter(|d| descends_from(d, &w.item.id, all))
                        .any(|d| self.activity(&d.item.id, cx) == Some(Activity::NeedsYou));
                    self.render_workstream_row(depth, w, children, hidden_needs, cx)
                }
                None => div().into_any_element(),
            },
        }
    }

    /// The project's Lead: its board and chat, the route with no workstream.
    fn render_lead_row(&mut self, project: &ProjectView, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let path = project.path.clone();
        let active = self.props.route.project_path() == Some(path.as_str())
            && self.props.route.item().is_none();
        let key = format!("projects-lead:{path}");
        let nav = self.nav.clone();
        // The rail's needs-you count takes in the Lead's own workstream, so its row shows it too.
        let needs = (self.lead_for(&path, cx).and_then(|l| l.workstream_id))
            .is_some_and(|ws| self.activity(&ws, cx) == Some(Activity::NeedsYou));
        let needs_dot = needs.then(|| {
            activity_dot(
                format!("projects-lead-dot:{path}"),
                Some(Activity::NeedsYou),
                &t,
            )
        });
        let el = panel_row(SharedString::from(key.clone()), active, t)
            .on_click(move |_, _, cx| {
                let _ = nav.update(cx, |this, cx| this.open_lead(&path, cx));
            })
            .child(
                div()
                    .w(zpx(14.0))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .text_color(t.ink_dim)
                    .child(icon(Key::Lead, Size::Xs)),
            )
            .child(div().flex_1().min_w_0().truncate().child("Lead Engineer"))
            .children(needs_dot)
            .child(
                div()
                    .flex_none()
                    .text_color(t.ink_dim.opacity(0.7))
                    .child(icon(Key::MainCheckout, Size::Xs)),
            );
        tracked(key.clone(), anchor(key, el, cx)).into_any_element()
    }

    fn render_workstream_row(
        &mut self,
        depth: usize,
        w: &WorkstreamView,
        children: usize,
        hidden_needs: bool,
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
                .flex_none()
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
        let el = panel_row(SharedString::from(key.clone()), active, t)
            .pl(zpx(12.0 + 16.0 * depth as f32))
            .when(archiving, |el| el.opacity(0.5))
            .on_click({
                let (nav, id) = (nav.clone(), id.clone());
                move |_, _, cx| {
                    let _ = nav.update(cx, |this, cx| this.open_workstream(&id, cx));
                }
            })
            .child(
                div()
                    .w(zpx(14.0))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .child(if archiving {
                        Navigation::archiving_mark(format!("archiving:{id}"), &t)
                    } else {
                        // Folded, it speaks for its hidden children that need you too.
                        let activity = match collapsed && hidden_needs {
                            true => Some(Activity::NeedsYou),
                            false => self.activity(&id, cx),
                        };
                        activity_dot(format!("workstreams-dot:{id}"), activity, &t)
                    }),
            )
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
            .children(toggle)
            .when(pinned, |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim.opacity(0.7))
                        .child(icon(Key::Pin, Size::Xs)),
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
        tracked(key, el).into_any_element()
    }
}

/// A 32px panel row: selected rows fill and carry the 3px accent bar.
fn panel_row(id: SharedString, active: bool, t: Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .w_full()
        .h(zpx(PANEL_ROW_H))
        .rounded(zpx(8.0))
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(zpx(10.0))
        .pl(zpx(12.0))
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
}

/// The project tree with each pinned root's subtree moved to the top, in pin order; a pinned
/// child stays under its parent.
fn pinned_first<'a>(
    ordered: Vec<(usize, &'a WorkstreamView)>,
    pins: &[String],
) -> Vec<(usize, &'a WorkstreamView)> {
    let trees = ordered.into_iter().fold(
        Vec::<Vec<(usize, &WorkstreamView)>>::new(),
        |mut trees, row| {
            match (row.0, trees.last_mut()) {
                (depth, Some(tree)) if depth > 0 => tree.push(row),
                _ => trees.push(vec![row]),
            }
            trees
        },
    );
    let pin_at = |tree: &[(usize, &WorkstreamView)]| {
        tree.first()
            .and_then(|(_, w)| pins.iter().position(|p| *p == w.item.id))
            .unwrap_or(usize::MAX)
    };
    let mut trees = trees;
    trees.sort_by_key(|tree| pin_at(tree));
    trees.into_iter().flatten().collect()
}

/// A project's actions, for the panel header's ▾ and the rail tile's context menu.
fn project_menu(
    menu: PopupMenu,
    nav: &WeakEntity<Navigation>,
    path: &str,
    with_open: bool,
) -> PopupMenu {
    let (open, new, settings, remove) = (nav.clone(), nav.clone(), nav.clone(), nav.clone());
    let (p1, p2, p3, p4) = (
        path.to_string(),
        path.to_string(),
        path.to_string(),
        path.to_string(),
    );
    menu.when(with_open, |menu| {
        menu.item(menu_item("menu:open", "Open").on_click(move |_, _, cx| {
            let _ = open.update(cx, |n, cx| n.show_project(&p1, cx));
        }))
    })
    .item(
        menu_item("menu:new-workstream", "New workstream…").on_click(move |_, window, cx| {
            let _ = new.update(cx, |n, cx| {
                n.go(Route::project(&p2), cx);
                n.new_workstream(window, cx)
            });
        }),
    )
    .item(
        menu_item("menu:project-settings", "Project settings…").on_click(move |_, window, cx| {
            let _ = settings.update(cx, |n, cx| n.project_settings(&p3, window, cx));
        }),
    )
    .separator()
    .item(
        danger_menu_item("menu:remove-project", "Remove project…").on_click(
            move |_, window, cx| {
                let _ = remove.update(cx, |n, cx| n.remove_project_dialog(&p4, window, cx));
            },
        ),
    )
}

/// A project tile's picture: the owner's avatar inset in the tile, else its letter filling it.
fn tile_picture(project: &ProjectView, source: Option<Arc<Image>>, t: Tokens) -> AnyElement {
    match source {
        Some(_) => avatar(
            &project.mapped_name,
            source,
            30.0,
            6.0,
            "project",
            &project.path,
            t,
        ),
        None => avatar(
            &project.mapped_name,
            None,
            TILE,
            TILE_RADIUS,
            "project",
            &project.path,
            t,
        ),
    }
}

impl Sidebar {
    /// A tile the pointer entered or left; leaving one never clears another's.
    fn hover_tile(&mut self, key: &SharedString, on: bool, cx: &mut Context<Self>) {
        let next = match on {
            true => Some(key.clone()),
            false => self.hovered_tile.clone().filter(|k| k != key),
        };
        if next != self.hovered_tile {
            self.hovered_tile = next;
            cx.notify();
        }
    }

    /// The far-left rail: the mark (Home), a project tile each, then add-project and Library.
    fn render_rail(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let hover = RailHover {
            hovered: self.hovered_tile.clone(),
            sidebar: cx.weak_entity(),
        };
        let nav = self.nav.clone();
        let route = self.props.route.clone();
        let multiplexed = self
            .services
            .settings
            .read(cx)
            .view()
            .is_some_and(|s| s.multiplexer.enabled);
        let home_title = match multiplexed {
            true => "Home · Multiplexer mode on (Settings → CLI agents)",
            false => "Home",
        };
        let state_of = |on: bool| match on {
            true => TileState::Active,
            false => TileState::Rest,
        };
        let home = tracked(
            "rail-home",
            rail_slot(
                "rail-home".into(),
                home_title.into(),
                None,
                &hover,
                state_of(route == Route::Home),
                t,
                |tile| {
                    let nav = nav.clone();
                    tile.text_color(t.ink)
                        .on_click(move |_, _, cx| {
                            let _ = nav.update(cx, |n, cx| n.go(Route::Home, cx));
                        })
                        .child(hyprlayer_ui::brand::hyprlayer_mark(zpx(26.0), t.ink, false))
                },
            ),
        );
        let separator = div()
            .flex_none()
            .my(zpx(8.0))
            .w(zpx(24.0))
            .h(zpx(2.0))
            .rounded(zpx(1.0))
            .bg(t.edge);
        let projects = self.projects(cx).map(<[_]>::to_vec).unwrap_or_default();
        let all = self
            .services
            .workstreams
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let activity = |workstream: &str| {
            self.nav
                .upgrade()
                .and_then(|n| n.read(cx).row_activity(workstream, cx))
        };
        let tiles: Vec<AnyElement> = projects
            .iter()
            .map(|project| {
                let path = project.path.clone();
                let activities: Vec<Activity> = all
                    .iter()
                    .filter(|w| w.item.project_path == path)
                    .filter_map(|w| activity(&w.item.id))
                    .collect();
                let needs = activities
                    .iter()
                    .filter(|a| **a == Activity::NeedsYou)
                    .count();
                let busy = activities
                    .iter()
                    .any(|a| a.running() || *a == Activity::Error);
                let state = match (route.project_path() == Some(path.as_str()), busy) {
                    (true, _) => TileState::Active,
                    (false, true) => TileState::Activity,
                    (false, false) => TileState::Rest,
                };
                let picture = self.avatar_of(Some(project), cx);
                let key = SharedString::from(format!("projects:{path}"));
                let (nav, menu_nav, menu_path) = (nav.clone(), nav.clone(), path.clone());
                let title = match (state, self.props.compact, self.props.sidebar_collapsed) {
                    (TileState::Active, false, true) => {
                        format!("Show {} panel", project.mapped_name)
                    }
                    (TileState::Active, false, false) => {
                        format!("Hide {} panel", project.mapped_name)
                    }
                    _ => project.mapped_name.clone(),
                };
                // Discord's tooltip leads with the server's badge; ours says git or plain folder.
                let glyph = match project.source {
                    ProjectSource::Folder => Key::Folder,
                    _ => Key::Branch,
                };
                let slot = rail_slot(
                    key.clone(),
                    title.into(),
                    Some(glyph),
                    &hover,
                    state,
                    t,
                    |tile| {
                        tile.on_click(move |_, _, cx| {
                            let _ = nav.update(cx, |n, cx| n.open_project(&path, cx));
                        })
                        .context_menu(move |menu, window, _| {
                            project_menu(sized_menu(menu, window), &menu_nav, &menu_path, true)
                        })
                        .child(tile_picture(project, picture, t))
                    },
                )
                .when(needs > 0, |el| el.child(needs_badge(needs, t)));
                tracked(key.clone(), anchor(key, slot, cx)).into_any_element()
            })
            .collect();
        let add = tracked(
            "projects-add",
            anchor(
                "projects-add",
                rail_slot(
                    "projects-add".into(),
                    "Add a project".into(),
                    None,
                    &hover,
                    TileState::Rest,
                    t,
                    |tile| {
                        let nav = nav.clone();
                        // A light disc with a dark plus, on the plain tile.
                        tile.on_click(move |_, window, cx| {
                            let _ = nav.update(cx, |this, cx| {
                                this.add_project(Mode::Clone, None, window, cx)
                            });
                        })
                        .child(
                            div()
                                .size(zpx(20.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(t.ink)
                                .text_color(t.surface)
                                .child(icon(Key::Add, Size::Sm)),
                        )
                    },
                ),
                cx,
            ),
        );
        let library_on = route == Route::Library;
        let library = tracked(
            "rail-library",
            rail_slot(
                "rail-library".into(),
                "Library".into(),
                None,
                &hover,
                state_of(library_on),
                t,
                |tile| {
                    let nav = nav.clone();
                    tile.when(library_on, |el| el.text_color(t.ink))
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(move |_, _, cx| {
                            let _ = nav.update(cx, |n, cx| {
                                let to = if n.route == Route::Library {
                                    Route::Home
                                } else {
                                    Route::Library
                                };
                                n.go(to, cx)
                            });
                        })
                        .child(icon(Key::Library, Size::Lg))
                },
            ),
        );
        tracked(
            "rail",
            div()
                .id("rail")
                .relative()
                .w(zpx(RAIL_W))
                .h_full()
                .flex_none()
                .flex()
                .flex_col()
                .items_center()
                .pb(zpx(12.0))
                .bg(t.surface)
                .child(home)
                .child(separator)
                .child(
                    div()
                        .id("rail-projects")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(zpx(8.0))
                        // Room for the last tile's badge, which hangs below it.
                        .pb(zpx(8.0))
                        .children(tiles),
                )
                .child(
                    div()
                        .flex_none()
                        .pt(zpx(8.0))
                        .flex()
                        .flex_col()
                        .gap(zpx(8.0))
                        .child(add)
                        .child(library),
                ),
        )
        .into_any_element()
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let rail = self.render_rail(cx);
        let panel = self
            .props
            .sidebar_width
            .map(|w| self.render_panel(w, true, cx));
        div().size_full().flex().child(rail).children(panel)
    }
}

impl Navigation {
    /// A rail tile's click: [`Self::show_project`], except that the selected project's tile
    /// folds or unfolds its panel instead, or opens and closes its drawer when compact.
    pub fn open_project(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.route.project_path() == Some(path) {
            return self.toggle_project_sidebar(cx);
        }
        self.show_project(path, cx);
    }

    /// The project at the workstream it last showed, else its Lead, with its panel shown, even
    /// when it is the selected project: the tile menu's Open.
    pub fn show_project(&mut self, path: &str, cx: &mut Context<Self>) {
        let docked = !self.compact();
        let last = (self.last_items.get(path).cloned().flatten()).filter(|id| {
            self.workstream(id, cx)
                .is_some_and(|w| w.item.project_path == path)
        });
        let route = match last {
            Some(id) => Route::workstream(path, &id),
            None => Route::project(path),
        };
        self.go(route, cx);
        // Compact, the panel is a drawer, so the tile opens that.
        if self.compact() && self.route.project_path().is_some() {
            self.set_drawer(Some(Drawer::Project));
        }
        if docked {
            self.fold_panel(false, cx);
        }
        cx.emit(NavEvent::ProjectClicked(path.to_string()));
    }

    /// The panel's Lead Engineer row: the project's board, where its Lead's dock sits.
    pub fn open_lead(&mut self, path: &str, cx: &mut Context<Self>) {
        self.go(Route::project(path), cx);
        cx.emit(NavEvent::ProjectClicked(path.to_string()));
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
/// A row's activity dot, pulsing while its agent runs.
fn activity_dot(key: String, activity: Option<Activity>, t: &Tokens) -> AnyElement {
    let fill = activity_fill(activity, t);
    dot::pulsing(key, 6.0, fill, activity.is_some_and(Activity::running))
}

/// Whether `w` sits anywhere under `ancestor`, by parent links (a cycle ends the walk).
fn descends_from(w: &WorkstreamView, ancestor: &str, all: &[WorkstreamView]) -> bool {
    let parent_of = |id: &str| {
        all.iter()
            .find(|x| x.item.id == id)
            .and_then(|x| x.item.parent_workstream_id.clone())
    };
    let mut seen = vec![w.item.id.clone()];
    let mut at = w.item.parent_workstream_id.clone();
    while let Some(id) = at {
        if id == ancestor {
            return true;
        }
        if seen.contains(&id) {
            return false;
        }
        at = parent_of(&id);
        seen.push(id);
    }
    false
}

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
