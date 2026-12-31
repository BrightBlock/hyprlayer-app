//! The sidebar (`Root.tsx`'s rail and project panel) and Open Project.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, BoxShadow, Context, Div, Entity, FocusHandle, FontWeight,
    Hsla, Image, ImageFormat, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    MouseButton, ParentElement as _, Render, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div, list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::repos::RepoPathStatus;
use hyprlayer_core::runtime::avatars::{AvatarFormat, github_owner};
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::worktree::thoughts_links::LinkStatus;
use hyprlayer_models::{LeadView, ProjectIcon, ProjectSource, WorktreeMode};
use hyprlayer_proto::{Features, WireError};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::critter;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::rows::header_height;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, rgb_hex, tokens};
use hyprlayer_ui::track::{
    anchor, beside_tip, danger_menu_item, menu_item, sized_menu, tip, tracked,
};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::connection::Status;
use crate::features::board::{place, pr_number};
use crate::features::dashboard::{self, fleet::Activity};
use crate::features::library::{ThoughtsSync, rail_badge, rail_card, rail_glyph};
use crate::features::session::subagents::{self, Ask};
use crate::features::session::tab::SessionTab;
use crate::features::workstreams;
use crate::keymap::Dismiss;
use crate::list::changed_span;
use crate::navigation::{Drawer, NavEvent, Navigation, Route};
use crate::query::{Query, fetch};
use crate::services::{Services, agent_title};
use crate::state::merge_line::{SidebarBadge, resolve_sidebar_status};

pub(crate) mod add;
pub mod browse;
pub(crate) mod face;
mod filter;
pub mod path;
mod rail_drag;
pub(crate) mod remove;
pub(crate) mod row;
pub(crate) mod settings;

pub use add::Mode;

pub use crate::navigation::drawer::RAIL as RAIL_W;

type RepoAvatar = Entity<Query<String, Option<Arc<Image>>>>;
type IconKey = (String, String);
type IconImage = Entity<Query<IconKey, Option<Arc<Image>>>>;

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

async fn read_icon_image(
    client: Arc<RpcClient>,
    (path, _): IconKey,
) -> Result<Option<Arc<Image>>, WireError> {
    if !client.server_features().project_icons {
        return Ok(None);
    }
    // server-compat: gated on project_icons
    let found = client.get_project_icon_image(path).await?;
    Ok(found
        .and_then(|found| B64.decode(&found.data).ok())
        .map(|bytes| Arc::new(Image::from_bytes(ImageFormat::Png, bytes))))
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
    pub practice: bool,
    pub pins: Vec<String>,
    pub critter_slots: BTreeMap<String, u8>,
    pub critter_set: critter::Set,
    pub reduce_motion: bool,
    pub collapsed_parents: BTreeSet<String>,
    pub archiving: BTreeSet<String>,
    pub tab_activity_rev: u64,
    pub tabs_rev: u64,
    pub thoughts: Option<Entity<ThoughtsSync>>,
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
            practice: false,
            pins: Vec::new(),
            critter_slots: BTreeMap::new(),
            critter_set: critter::Set::Classic,
            reduce_motion: false,
            collapsed_parents: BTreeSet::new(),
            archiving: BTreeSet::new(),
            tab_activity_rev: 0,
            tabs_rev: 0,
            thoughts: None,
        }
    }
}

#[derive(Default)]
struct NeedsYouTrack {
    active: bool,
    seq: u64,
    started_at: Option<Instant>,
}

pub struct Sidebar {
    nav: WeakEntity<Navigation>,
    services: Services,
    leads: Entity<Query<(), Vec<LeadView>>>,
    list: ProjectsList,
    avatars: HashMap<String, (RepoAvatar, Subscription)>,
    icons: HashMap<IconKey, (IconImage, Subscription)>,
    features: Features,
    props: SidebarProps,
    filter: Option<filter::Filter>,
    renders: u64,
    rendered_hues: HashMap<String, String>,
    needs_you: HashMap<String, NeedsYouTrack>,
    needs_you_seeded: bool,
    hovered_tile: Option<SharedString>,
    rail_scroll: ScrollHandle,
    rail_press: Option<(String, gpui::Point<gpui::Pixels>)>,
    rail_drag: Option<rail_drag::RailDrag>,
    rail_saves: rail_drag::ReorderSaves,
    library_focus: FocusHandle,
    thoughts: Option<Subscription>,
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
    Hint,
    NoMatch(filter::FilterState),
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

const SLOT_H: f32 = 40.0;
const TILE: f32 = 40.0;
const TILE_RADIUS: f32 = 10.0;
pub const BOX_RADIUS: f32 = 12.0;

#[derive(Clone, Copy, PartialEq)]
enum TileState {
    Rest,
    Activity,
    Active,
}

fn ring(color: Hsla) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color,
        offset: gpui::point(gpui::px(0.0), gpui::px(0.0)),
        blur_radius: gpui::px(0.0),
        spread_radius: gpui::px(2.0),
        inset: false,
    }]
}

fn rail_pills(group: SharedString, state: TileState, dragging: bool, t: Tokens) -> Vec<Div> {
    let pill = |height: f32, color: Hsla| {
        div()
            .absolute()
            .left_0()
            .top(zpx((SLOT_H - height) / 2.0))
            .w(zpx(4.0))
            .h(zpx(height))
            .rounded_r(zpx(4.0))
            .bg(color)
    };
    let hover = (!dragging).then(|| {
        pill(16.0, t.ink)
            .invisible()
            .group_hover(group, |s| s.visible())
    });
    match state {
        TileState::Active => vec![pill(32.0, t.accent)],
        TileState::Activity => std::iter::once(pill(8.0, t.ink)).chain(hover).collect(),
        TileState::Rest => hover.into_iter().collect(),
    }
}

fn rail_slot<E: IntoElement>(
    id: SharedString,
    (title, glyph): (SharedString, Option<Key>),
    hover: &RailHover,
    state: TileState,
    t: Tokens,
    card: Option<AnyElement>,
    build: impl FnOnce(Stateful<Div>) -> E,
) -> Div {
    let group = SharedString::from(format!("rail-slot:{id}"));
    let tip = (!hover.dragging && hover.hovered.as_ref() == Some(&id))
        .then(|| beside_tip(glyph, title, t));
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
        .bg(t.surface_2)
        .text_color(t.ink_dim)
        .on_hover(move |on, _, cx| {
            let _ = sidebar.update(cx, |this, cx| this.hover_tile(&key, *on, cx));
        })
        .when(!active && !hover.dragging, |el| {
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
        .children(rail_pills(group, state, hover.dragging, t))
        .child(
            div()
                .relative()
                .flex_none()
                .size(zpx(TILE))
                .child(build(tile))
                .children(card.or(tip)),
        )
}

#[derive(Clone)]
struct RailHover {
    hovered: Option<SharedString>,
    dragging: bool,
    sidebar: WeakEntity<Sidebar>,
}

fn toggle_library(nav: &WeakEntity<Navigation>, cx: &mut App) {
    let _ = nav.update(cx, |n, cx| {
        let to = if n.route == Route::Library {
            Route::Home
        } else {
            Route::Library
        };
        n.go(to, cx)
    });
}

fn badge_shell(fill: Hsla, t: Tokens) -> Div {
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
        .bg(fill)
        .flex()
        .items_center()
        .justify_center()
        .typed(Type::Meta)
        .font_weight(FontWeight::BOLD)
}

fn needs_badge(count: usize, t: Tokens) -> Div {
    badge_shell(t.warn, t)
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

fn main_checkout_mark(key: Key, color: Hsla) -> AnyElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .text_color(color)
        .child(icon(key, Size::Xs))
        .into_any_element()
}

fn location_mark(w: &WorkstreamView, t: Tokens) -> Option<AnyElement> {
    let item = &w.item;
    let base = item.base_branch.trim_start_matches("origin/");
    let off_base = !item.branch.is_empty() && item.branch != base;
    let detached = w.git.exists && w.git.branch.is_none();
    match item.worktree_mode {
        WorktreeMode::Inplace if off_base && !detached => {
            Some(main_checkout_mark(Key::Worktree, t.accent))
        }
        WorktreeMode::Inplace | WorktreeMode::Folder => Some(main_checkout_mark(
            Key::MainCheckout,
            t.ink_dim.opacity(0.7),
        )),
        _ => None,
    }
}

fn branch_line(w: &WorkstreamView) -> String {
    let branch = Some(place(w)).filter(|b| !b.is_empty());
    let pr = pr_number(w).map(|n| format!("#{n}"));
    branch.into_iter().chain(pr).collect::<Vec<_>>().join(" · ")
}

fn hidden_ask(needy: usize) -> String {
    match needy {
        1 => "1 child".to_string(),
        n => format!("{n} children"),
    }
}

fn short_ask(ask: &Ask) -> String {
    if *ask == Ask::question() {
        "Question".to_string()
    } else if *ask == Ask::any_permission() {
        "Permission".to_string()
    } else {
        ask.line()
    }
}

impl Sidebar {
    pub(crate) fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        leads: Entity<Query<(), Vec<LeadView>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&services.connection, |_, _, cx| cx.notify()),
            cx.observe(&services.bootstrap, |this, _, cx| {
                this.reconcile_pending_order(cx);
                this.sync_pictures(cx);
                cx.notify();
            }),
            cx.observe(&services.workstreams, |_, _, cx| cx.notify()),
            cx.observe(&services.sessions, |_, _, cx| cx.notify()),
            cx.observe(&services.ptys, |_, _, cx| cx.notify()),
            cx.observe(&services.settings, |_, _, cx| cx.notify()),
            cx.observe(&services.merge_lines, |_, _, cx| cx.notify()),
            cx.observe(&leads, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            nav,
            services,
            leads,
            list: ProjectsList::default(),
            avatars: HashMap::new(),
            icons: HashMap::new(),
            features: Features::default(),
            props: SidebarProps::default(),
            filter: None,
            renders: 0,
            rendered_hues: HashMap::new(),
            needs_you: HashMap::new(),
            needs_you_seeded: false,
            hovered_tile: None,
            rail_scroll: ScrollHandle::new(),
            rail_press: None,
            rail_drag: None,
            rail_saves: rail_drag::ReorderSaves::default(),
            library_focus: cx.focus_handle().tab_stop(true),
            thoughts: None,
            _subscriptions: subscriptions,
        };
        this.sync_pictures(cx);
        this
    }

    pub(crate) fn sync(&mut self, props: SidebarProps, cx: &mut Context<Self>) {
        if self.props != props {
            if self.props.thoughts != props.thoughts {
                self.thoughts = props
                    .thoughts
                    .as_ref()
                    .map(|sync| cx.observe(sync, |_, _, cx| cx.notify()));
            }
            if props.critter_set != critter::Set::SciFi {
                self.needs_you.clear();
                self.needs_you_seeded = false;
            }
            self.leave_filtered_project(props.route.project_path());
            self.props = props;
            cx.notify();
        }
    }

    fn sync_needs_you(&mut self, cx: &App) {
        if self.props.critter_set != critter::Set::SciFi {
            self.needs_you.clear();
            self.needs_you_seeded = false;
            return;
        }
        if !matches!(
            self.services.connection.read(cx).status(),
            Status::Connected { .. }
        ) {
            self.needs_you_seeded = false;
            return;
        }
        let Some(all) = self.services.workstreams.read(cx).current(cx) else {
            return;
        };
        let ready = self.services.sessions.read(cx).current(cx).is_some()
            && self.services.ptys.read(cx).current(cx).is_some()
            && self.leads.read(cx).current(cx).is_some();
        if !self.needs_you_seeded && !ready {
            return;
        }
        let now = Instant::now();
        let own_needs_you: HashSet<&str> = all
            .iter()
            .filter(|w| {
                !self.props.archiving.contains(&w.item.id)
                    && self.badge(&w.item.project_path, &w.item.id, cx)
                        == Some(SidebarBadge::NeedsYou)
            })
            .map(|w| w.item.id.as_str())
            .collect();
        let needy_ancestors: HashSet<&str> =
            if self.props.collapsed_parents.is_empty() || own_needs_you.is_empty() {
                HashSet::new()
            } else {
                let parent_of: HashMap<&str, &str> = all
                    .iter()
                    .filter_map(|w| {
                        w.item
                            .parent_workstream_id
                            .as_deref()
                            .map(|p| (w.item.id.as_str(), p))
                    })
                    .collect();
                let mut ancestors = HashSet::new();
                for &id in &own_needs_you {
                    let mut seen = HashSet::new();
                    seen.insert(id);
                    let mut at = parent_of.get(id).copied();
                    while let Some(parent) = at {
                        if !seen.insert(parent) {
                            break;
                        }
                        ancestors.insert(parent);
                        at = parent_of.get(parent).copied();
                    }
                }
                ancestors
            };
        let live: HashSet<&str> = all.iter().map(|w| w.item.id.as_str()).collect();
        self.needs_you.retain(|id, _| live.contains(id.as_str()));
        for w in all {
            let id = &w.item.id;
            let hidden_needy =
                self.props.collapsed_parents.contains(id) && needy_ancestors.contains(id.as_str());
            let active = !self.props.archiving.contains(id)
                && (own_needs_you.contains(id.as_str()) || hidden_needy);
            let track = self.needs_you.entry(id.clone()).or_default();
            if !self.needs_you_seeded {
                track.active = active;
                track.started_at = None;
            } else if active && !track.active {
                track.active = true;
                track.seq += 1;
                track.started_at = Some(now);
            } else if !active && track.active {
                track.active = false;
                track.started_at = None;
            }
        }
        self.needs_you_seeded = true;
    }

    pub fn renders(&self) -> u64 {
        self.renders
    }

    pub fn rendered_hue(&self, id: &str) -> Option<&str> {
        self.rendered_hues.get(id).map(String::as_str)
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
    fn sync_pictures(&mut self, cx: &mut Context<Self>) {
        if let Some(client) = self.services.connection.read(cx).client() {
            self.features = client.server_features();
        }
        self.sync_icons(cx);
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

    fn sync_icons(&mut self, cx: &mut Context<Self>) {
        let features = self.features;
        let wanted: Vec<IconKey> = self
            .projects(cx)
            .into_iter()
            .flatten()
            .filter_map(|p| match face::effective_icon(p, features) {
                ProjectIcon::Image { image } => Some((p.path.clone(), image.clone())),
                _ => None,
            })
            .collect();
        self.icons.retain(|key, _| wanted.contains(key));
        for key in wanted {
            if self.icons.contains_key(&key) {
                continue;
            }
            let (connection, io) = (self.services.connection.clone(), self.services.io.clone());
            let read = fetch(|c: Arc<RpcClient>, key: IconKey| read_icon_image(c, key));
            let query = cx.new(|cx| Query::new(key.clone(), &[], read, connection, io, cx));
            let observed = cx.observe(&query, |_, _, cx| cx.notify());
            self.icons.insert(key, (query, observed));
        }
    }

    fn face_of(
        &self,
        project: &ProjectView,
        badges: &HashMap<String, face::Badge>,
        cx: &App,
    ) -> face::TileFace {
        face::tile_face(
            project,
            badges,
            self.features,
            self.avatar_of(Some(project), cx),
            self.image_of(project, cx),
        )
    }

    pub(crate) fn project_tile(
        &self,
        path: &str,
        look: face::Look,
        kind: &str,
        t: Tokens,
        cx: &App,
    ) -> Option<AnyElement> {
        let projects = self.projects(cx)?;
        let project = projects.iter().find(|p| p.path == path)?;
        let badges = face::badges(projects, self.features);
        let face = self.face_of(project, &badges, cx);
        Some(face::face_tile(
            &face,
            &project.mapped_name,
            look,
            kind,
            &project.path,
            t,
        ))
    }

    pub(crate) fn title_project(
        &self,
        path: &str,
        size: f32,
        t: Tokens,
        cx: &App,
    ) -> Option<(SharedString, AnyElement)> {
        let project = self.project(path, cx)?;
        let face = self.face_of(project, &HashMap::new(), cx);
        let picture = face::face_body(
            &face,
            &project.mapped_name,
            face::Look::bare(size),
            "titlebar-project",
            &project.path,
            t,
        );
        Some((project.mapped_name.clone().into(), picture))
    }

    pub(crate) fn features(&self) -> Features {
        self.features
    }

    pub(crate) fn project<'a>(&self, path: &str, cx: &'a App) -> Option<&'a ProjectView> {
        self.projects(cx)?.iter().find(|p| p.path == path)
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

    fn image_of(&self, project: &ProjectView, cx: &App) -> Option<Arc<Image>> {
        let ProjectIcon::Image { image } = &project.icon else {
            return None;
        };
        self.icons
            .get(&(project.path.clone(), image.clone()))?
            .0
            .read(cx)
            .last()
            .cloned()
            .flatten()
    }

    pub(super) fn badge(&self, project: &str, workstream: &str, cx: &App) -> Option<SidebarBadge> {
        self.status_for(project, workstream, cx).map(|s| s.badge)
    }

    fn status_for(&self, project: &str, workstream: &str, cx: &App) -> Option<row::Status> {
        let nav = self.nav.upgrade()?;
        let nav = nav.read(cx);
        let activity = nav.row_activity(workstream, cx);
        let ask = (activity == Some(Activity::NeedsYou))
            .then(|| nav.row_ask(workstream, cx))
            .flatten();
        let ml = self.services.merge_lines.read(cx);
        let matched = ml
            .enabled(cx)
            .then(|| ml.entry_for(project, workstream, cx))
            .flatten();
        resolve_sidebar_status(activity, ask, matched)
            .map(|(badge, ask)| row::Status { badge, ask })
    }

    pub(crate) fn render_panel(
        &mut self,
        width: f32,
        docked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // WHY: runs once per panel draw for both docked `Sidebar` and undocked `SidebarDrawer`
        // without reading `Navigation` while `Sidebar::sync` holds a mutable lease.
        self.sync_needs_you(cx);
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
        let filter_bar = selected.as_ref().and_then(|p| self.filter_bar(&p.path, cx));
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
                            .pb(zpx(row::GAP))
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
                .children(filter_bar)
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
                        let _ = nav.update(cx, |_, cx| {
                            cx.emit(NavEvent::OpenSetup(
                                hyprlayer_client::setup::SetupStart::Unfinished,
                            ))
                        });
                    })
                    .child("Setup required."),
            ))
            .into_any_element()
    }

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
        if self.props.practice {
            return row
                .child(
                    div()
                        .min_w_0()
                        .px(zpx(8.0))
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
                        ),
                )
                .into_any_element();
        }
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
        let filter = self.filter_button(&path, cx);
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
        .child(filter)
        .child(add)
        .into_any_element()
    }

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
        let row_of = |depth: usize, w: &WorkstreamView, children: usize| {
            let ws_idx = *ws_by_id.get(w.item.id.as_str())?;
            Some((
                format!("ws:{}:{depth}", w.item.id),
                PanelRow::Workstream {
                    ws_idx,
                    depth,
                    children,
                },
            ))
        };
        let lead = (format!("lead:{path}"), PanelRow::Lead);
        if let Some(state) = self.filter_for(path).filter(|_| !ordered.is_empty()) {
            let open = self.props.route.item();
            let kept: Vec<(String, PanelRow)> = ordered
                .iter()
                .filter(|(_, w)| open == Some(w.item.id.as_str()) || self.matches(w, state, cx))
                .filter_map(|(_, w)| row_of(0, w, 0))
                .collect();
            let none = kept
                .is_empty()
                .then(|| ("no-match".to_string(), PanelRow::NoMatch(state)));
            return std::iter::once(lead)
                .chain(kept)
                .chain(none)
                .map(|(key, row)| (row, key))
                .unzip();
        }
        let parent = |id: &str| {
            (ws_by_id.get(id))
                .and_then(|&idx| all[idx].item.parent_workstream_id.as_deref())
                .filter(|p| lead_ws.as_deref() != Some(*p))
        };
        let ancestors = |w: &WorkstreamView| {
            let mut seen = HashSet::from([w.item.id.clone()]);
            std::iter::successors(parent(&w.item.id), |id| parent(id))
                .take_while(move |id| seen.insert(id.to_string()))
        };
        let child_counts: HashMap<&str, usize> = ordered
            .iter()
            .flat_map(|(_, w)| ancestors(w))
            .fold(HashMap::new(), |mut counts, p| {
                *counts.entry(p).or_default() += 1;
                counts
            });
        let hidden_parent =
            |w: &WorkstreamView| ancestors(w).any(|id| self.props.collapsed_parents.contains(id));
        let workstreams = ordered
            .iter()
            .filter(|(_, w)| !hidden_parent(w))
            .filter_map(|(depth, w)| {
                let children = child_counts.get(w.item.id.as_str()).copied().unwrap_or(0);
                row_of(*depth, w, children)
            });
        let workstreams: Vec<(String, PanelRow)> = workstreams.collect();
        let hint = workstreams
            .is_empty()
            .then(|| ("hint".to_string(), PanelRow::Hint));
        std::iter::once(lead)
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
            PanelRow::Hint => note("No workstreams yet. The + above starts one.", tokens(cx)),
            PanelRow::NoMatch(state) => note(filter::nothing(state), tokens(cx)),
            PanelRow::Workstream {
                ws_idx,
                depth,
                children,
            } => match all.get(ws_idx) {
                Some(w) => {
                    let needy = all
                        .iter()
                        .filter(|_| children > 0)
                        .filter(|d| descends_from(d, &w.item.id, all))
                        .filter(|d| {
                            self.badge(&d.item.project_path, &d.item.id, cx)
                                == Some(SidebarBadge::NeedsYou)
                        })
                        .count();
                    self.render_workstream_row(depth, w, children, needy, cx)
                }
                None => div().into_any_element(),
            },
        }
    }

    fn render_lead_row(&mut self, project: &ProjectView, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let path = project.path.clone();
        let active = self.props.route.project_path() == Some(path.as_str())
            && self.props.route.item().is_none();
        let key = format!("projects-lead:{path}");
        let nav = self.nav.clone();
        let seat = self.lead_for(&path, cx).and_then(|l| l.workstream_id);
        let status = seat
            .as_deref()
            .and_then(|ws| self.status_for(&path, ws, cx));
        let branch = seat
            .and_then(|ws| self.services.workstream(&ws, cx))
            .map(|w| place(&w))
            .unwrap_or_default();
        let place = row::Place {
            mark: Some(main_checkout_mark(
                Key::MainCheckout,
                t.ink_dim.opacity(0.7),
            )),
            text: branch,
        };
        let lambda = div()
            .text_color(t.ink)
            .child(icon(Key::Lead, Size::Rail))
            .into_any_element();
        let lines = row::lines(
            "lead",
            "Lead Engineer",
            row::Marks::default(),
            status,
            place,
            t,
        );
        let id = SharedString::from(key.clone());
        let el = row::row(
            id,
            t.accent,
            active,
            self.props.critter_set,
            lambda,
            lines,
            t,
        )
        .on_click(move |_, window, cx| {
            let _ = nav.update(cx, |this, cx| this.open_lead(&path, window, cx));
        });
        tracked(key.clone(), anchor(key, el, cx)).into_any_element()
    }

    fn render_workstream_row(
        &mut self,
        depth: usize,
        w: &WorkstreamView,
        children: usize,
        needy: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = w.item.id.clone();
        let key = format!("workstreams:{id}");
        let active = self.props.route.item() == Some(id.as_str());
        let collapsed = self.props.collapsed_parents.contains(&id);
        let pinned = self.props.pins.contains(&id);
        let archiving = self.props.archiving.contains(&id);
        let practice = self.props.practice;
        let toggle = (children > 0 && !practice).then(|| {
            let id = id.clone();
            div()
                .id(SharedString::from(format!("workstreams-toggle:{id}")))
                .flex_none()
                .h(zpx(18.0))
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
        let seed = critter::seed(&id);
        let slot = self
            .props
            .critter_slots
            .get(&id)
            .copied()
            .map_or(seed, usize::from);
        let hue = t.critters.pick(slot);
        self.rendered_hues.insert(id.clone(), rgb_hex(hue));
        let role = row::role_of(w.item.stage);
        let own = self.status_for(&w.item.project_path, &id, cx);
        let asks = |s: &row::Status| s.badge == SidebarBadge::NeedsYou;
        let status = match own {
            _ if archiving => None,
            own if collapsed && needy > 0 && !own.as_ref().is_some_and(asks) => Some(row::Status {
                badge: SidebarBadge::NeedsYou,
                ask: Some(hidden_ask(needy)),
            }),
            own => own,
        };
        let pose = match status.as_ref().map(|s| s.badge) {
            Some(badge) if badge.running() => critter::Pose::Busy,
            Some(SidebarBadge::NeedsYou) => critter::Pose::NeedsYou,
            Some(SidebarBadge::Failed) => critter::Pose::Failed,
            _ => critter::Pose::Rest,
        };
        let rise = self.needs_you.get(&id).and_then(|track| {
            track.started_at.map(|started_at| critter::HandsRise {
                seq: track.seq,
                started_at,
            })
        });
        let figure = if archiving {
            Navigation::archiving_mark(format!("archiving:{id}"), Size::Rail, &t)
        } else {
            critter::sidebar(
                critter::SidebarSpec {
                    set: self.props.critter_set,
                    id: format!("workstreams-critter:{id}").into(),
                    role,
                    pose,
                    hue,
                    seed,
                    rise,
                    tokens: &t,
                },
                cx,
            )
        };
        let count = (collapsed && children > 0).then(|| {
            div()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(children.to_string())
        });
        let marks = row::Marks {
            git: git_chip_view(t, w),
            pin: pinned.then(|| {
                div()
                    .flex_none()
                    .text_color(t.ink_dim.opacity(0.7))
                    .child(icon(Key::Pin, Size::Xs))
                    .into_any_element()
            }),
            fold: toggle.map(|toggle| {
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .children(count)
                    .child(toggle)
                    .into_any_element()
            }),
        };
        let place = row::Place {
            mark: location_mark(w, t),
            text: branch_line(w),
        };
        let lines = row::lines(&id, w.item.title.clone(), marks, status, place, t);
        let el = tracked(
            key.clone(),
            row::row(
                SharedString::from(key.clone()),
                hue,
                active,
                self.props.critter_set,
                figure,
                lines,
                t,
            )
            .when(archiving, |el| el.opacity(0.5))
            .on_click({
                let (nav, id) = (nav.clone(), id.clone());
                move |_, _, cx| {
                    let _ = nav.update(cx, |this, cx| this.open_workstream(&id, cx));
                }
            }),
        );
        let el: AnyElement = if practice {
            el.into_any_element()
        } else {
            el.context_menu({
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
            })
            .into_any_element()
        };
        div()
            .w_full()
            .pl(zpx(row::INDENT * depth as f32))
            .child(el)
            .into_any_element()
    }
}

pub(crate) fn assign_critter_slots(
    all: &[WorkstreamView],
    leads: &[LeadView],
    pins: &[String],
    slots: &mut BTreeMap<String, u8>,
) -> bool {
    let projects: BTreeSet<&str> = all.iter().map(|w| w.item.project_path.as_str()).collect();
    let mut changed = false;
    for path in projects {
        let lead_ws = leads
            .iter()
            .find(|l| l.project_path == path)
            .and_then(|l| l.workstream_id.as_deref());
        let ordered = pinned_first(tree(path, all, lead_ws), pins);
        let mut counts = [0usize; hyprlayer_ui::theme::Critters::SLOTS];
        for (_, w) in &ordered {
            if let Some(&slot) = slots.get(&w.item.id) {
                counts[usize::from(slot) % counts.len()] += 1;
            }
        }
        for (i, (_, w)) in ordered.iter().enumerate() {
            if slots.contains_key(&w.item.id) {
                continue;
            }
            let above = (i > 0)
                .then(|| {
                    slots
                        .get(&ordered[i - 1].1.item.id)
                        .map(|&s| usize::from(s) % counts.len())
                })
                .flatten();
            let below = ordered.get(i + 1).and_then(|(_, next)| {
                slots
                    .get(&next.item.id)
                    .map(|&s| usize::from(s) % counts.len())
            });
            let min = counts.iter().copied().min().unwrap_or(0);
            let least = (0..counts.len()).filter(|&s| counts[s] == min);
            let chosen = least
                .clone()
                .find(|&s| Some(s) != above && Some(s) != below)
                .or_else(|| least.clone().find(|&s| Some(s) != above))
                .or_else(|| least.clone().next())
                .unwrap_or(0);
            slots.insert(w.item.id.clone(), chosen as u8);
            counts[chosen] += 1;
            changed = true;
        }
    }
    changed
}

fn note(text: &'static str, t: Tokens) -> AnyElement {
    div()
        .mx(zpx(12.0))
        .mt(zpx(8.0))
        .typed(Type::Ui)
        .text_color(t.ink_4)
        .child(text)
        .into_any_element()
}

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

impl Sidebar {
    fn hover_tile(&mut self, key: &SharedString, on: bool, cx: &mut Context<Self>) {
        if on && self.rail_drag_lifted() {
            return;
        }
        if key.as_ref() == "rail-library"
            && let Some(sync) = &self.props.thoughts
        {
            sync.update(cx, |s, cx| s.hover_trigger(on, cx));
        }
        let next = match on {
            true => Some(key.clone()),
            false => self.hovered_tile.clone().filter(|k| k != key),
        };
        if next != self.hovered_tile {
            self.hovered_tile = next;
            cx.notify();
        }
    }

    fn render_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ordered = self.ordered_projects(cx);
        if let Some(drag) = &self.rail_drag {
            let gone = !ordered.iter().any(|p| p.path == drag.path);
            if gone || !cx.has_active_drag() {
                if gone && cx.has_active_drag() {
                    cx.stop_active_drag(window);
                }
                self.rail_drag = None;
            }
        }
        self.sync_rail_drag_scroll(ordered.len(), window);
        let dragging = self.rail_drag_lifted();
        let t = tokens(cx);
        let hover = RailHover {
            hovered: self.hovered_tile.clone(),
            dragging,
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
                (home_title.into(), None),
                &hover,
                state_of(route == Route::Home),
                t,
                None,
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
            .mt(zpx(8.0))
            .mb(zpx(4.0))
            .w(zpx(24.0))
            .h(zpx(2.0))
            .rounded(zpx(1.0))
            .bg(t.edge);
        let projects = match &self.rail_drag {
            Some(drag) => rail_drag::preview_order(&ordered, drag),
            None => ordered,
        };
        let practice = self.props.practice;
        let can_drag = projects.len() > 1 && !practice;
        let dragged_slot = self
            .rail_drag
            .as_ref()
            .filter(|drag| drag.lifted)
            .map(|drag| (drag.path.as_str(), drag.inside));
        let badges = face::badges(&projects, self.features);
        let all = self
            .services
            .workstreams
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_default();
        let badges_of = |project: &str, workstream: &str| self.badge(project, workstream, cx);
        let sidebar = cx.weak_entity();
        let tiles: Vec<AnyElement> = projects
            .iter()
            .map(|project| {
                let path = project.path.clone();
                let badges_list: Vec<SidebarBadge> = all
                    .iter()
                    .filter(|w| w.item.project_path == path)
                    .filter_map(|w| badges_of(&path, &w.item.id))
                    .collect();
                let needs = badges_list
                    .iter()
                    .filter(|b| **b == SidebarBadge::NeedsYou)
                    .count();
                let busy = badges_list
                    .iter()
                    .any(|b| b.running() || *b == SidebarBadge::Failed);
                let state = match (route.project_path() == Some(path.as_str()), busy) {
                    (true, _) => TileState::Active,
                    (false, true) => TileState::Activity,
                    (false, false) => TileState::Rest,
                };
                let key = SharedString::from(format!("projects:{path}"));
                if let Some((_, inside)) = dragged_slot.filter(|(p, _)| *p == path.as_str()) {
                    let slot = rail_drag::rail_drop_slot(state, inside, t);
                    return tracked(key.clone(), anchor(key, slot, cx)).into_any_element();
                }
                let face = self.face_of(project, &badges, cx);
                let body = face::face_body(
                    &face,
                    &project.mapped_name,
                    face::Look::RAIL,
                    "project",
                    &path,
                    t,
                );
                let badge = face::face_badge(&face, face::Look::RAIL, "project", &path, t);
                let (nav, menu_nav, menu_path) = (nav.clone(), nav.clone(), path.clone());
                let (
                    drag_sidebar,
                    press_sidebar,
                    click_sidebar,
                    drag_face,
                    drag_name,
                    drag_path,
                    press_path,
                ) = (
                    sidebar.clone(),
                    sidebar.clone(),
                    sidebar.clone(),
                    face.clone(),
                    project.mapped_name.clone(),
                    path.clone(),
                    path.clone(),
                );
                let title = match (state, self.props.compact, self.props.sidebar_collapsed) {
                    (TileState::Active, false, true) => {
                        format!("Show {} panel", project.mapped_name)
                    }
                    (TileState::Active, false, false) => {
                        format!("Hide {} panel", project.mapped_name)
                    }
                    _ => project.mapped_name.clone(),
                };
                let glyph = match project.source {
                    ProjectSource::Folder => Key::Folder,
                    _ => Key::Branch,
                };
                let slot = rail_slot(
                    key.clone(),
                    (title.into(), Some(glyph)),
                    &hover,
                    state,
                    t,
                    None,
                    |tile| {
                        let tile = tile
                            .on_click(move |_, _, cx| {
                                let _ = click_sidebar.update(cx, |this, _| {
                                    this.clear_rail_press();
                                });
                                let _ = nav.update(cx, |n, cx| n.open_project(&path, cx));
                            })
                            .when(can_drag, |el| {
                                let ghost_sidebar = drag_sidebar.clone();
                                el.on_mouse_down(MouseButton::Left, move |e, _, cx| {
                                    let _ = press_sidebar.update(cx, |this, _| {
                                        this.record_rail_press(press_path.clone(), e.position);
                                    });
                                })
                                .on_drag(
                                    rail_drag::DraggedProject { path: drag_path },
                                    move |dragged, _, window, cx| {
                                        let _ = drag_sidebar.update(cx, |this, cx| {
                                            this.begin_rail_drag(dragged.path.clone(), window, cx);
                                        });
                                        cx.new(|_| {
                                            rail_drag::DraggedProjectTile::new(
                                                ghost_sidebar.clone(),
                                                drag_face.clone(),
                                                drag_name.clone(),
                                                dragged.path.clone(),
                                                needs,
                                            )
                                        })
                                    },
                                )
                            })
                            .child(body);
                        let tile: AnyElement = if practice {
                            tile.into_any_element()
                        } else {
                            tile.context_menu(move |menu, window, _| {
                                project_menu(sized_menu(menu, window), &menu_nav, &menu_path, true)
                            })
                            .into_any_element()
                        };
                        div()
                            .relative()
                            .flex_none()
                            .size(zpx(TILE))
                            .child(tile)
                            .children(badge)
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
                    ("Add a project".into(), None),
                    &hover,
                    TileState::Rest,
                    t,
                    None,
                    |tile| {
                        let nav = nav.clone();
                        tile.when(!practice, |el| {
                            el.on_click(move |_, window, cx| {
                                let _ = nav.update(cx, |this, cx| {
                                    this.add_project(Mode::Clone, None, window, cx)
                                });
                            })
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
        let thoughts = self.props.thoughts.clone();
        let dim = thoughts
            .as_ref()
            .is_some_and(|sync| sync.read(cx).rail_dim(cx));
        let card = thoughts
            .as_ref()
            .and_then(|sync| rail_card(sync, nav.clone(), cx));
        let glyph = match &thoughts {
            Some(sync) => rail_glyph(sync, cx),
            None => icon(Key::Library, Size::Lg).into_any_element(),
        };
        let sync_badge = thoughts
            .as_ref()
            .and_then(|sync| rail_badge(sync, |fill| badge_shell(fill, t), cx));
        let (focus, focus_on_menu) = (self.library_focus.clone(), self.library_focus.clone());
        let library = tracked(
            "rail-library",
            rail_slot(
                "rail-library".into(),
                ("Library".into(), None),
                &hover,
                state_of(library_on),
                t,
                card,
                |tile| {
                    let nav = nav.clone();
                    let (menu, keys, dismiss) =
                        (thoughts.clone(), thoughts.clone(), thoughts.clone());
                    tile.when(library_on, |el| el.text_color(t.ink))
                        .when(dim && !library_on, |el| el.text_color(t.ink_4))
                        .hover(move |s| s.text_color(t.ink))
                        .track_focus(&focus)
                        .on_click(move |_, _, cx| toggle_library(&nav, cx))
                        .when(!practice, |el| {
                            el.on_mouse_down(MouseButton::Right, move |_, window, cx| {
                                window.focus(&focus_on_menu, cx);
                                if let Some(sync) = &menu {
                                    sync.update(cx, |s, cx| s.open_card(cx));
                                }
                            })
                            .on_key_down(move |event, _, cx| {
                                let key = event.keystroke.key.as_str();
                                let opens = key == "menu"
                                    || (key == "f10" && event.keystroke.modifiers.shift);
                                if let Some(sync) = keys.as_ref().filter(|_| opens) {
                                    sync.update(cx, |s, cx| s.open_card(cx));
                                }
                            })
                        })
                        .focus_visible(move |s| {
                            s.text_color(t.ink).shadow(ring(t.ink.opacity(0.14)))
                        })
                        .on_action(move |_: &Dismiss, _, cx| match &dismiss {
                            Some(sync) if sync.read(cx).card_open(cx) => {
                                sync.update(cx, |s, cx| s.close_card(cx))
                            }
                            _ => cx.propagate(),
                        })
                        .child(glyph)
                },
            )
            .children(sync_badge),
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
                        .track_scroll(&self.rail_scroll)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(zpx(rail_drag::RAIL_GAP))
                        .pt(zpx(rail_drag::RAIL_TOP_PAD))
                        .pb(zpx(8.0))
                        .when(dragging, |el| el.cursor_grabbing())
                        .on_drag_move::<rail_drag::DraggedProject>(
                            cx.listener(Self::move_rail_drag),
                        )
                        .on_drop::<rail_drag::DraggedProject>(cx.listener(Self::drop_rail_drag))
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.cancel_rail_drag(cx)),
                        )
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let rail = self.render_rail(window, cx);
        let panel = self
            .props
            .sidebar_width
            .map(|w| self.render_panel(w, true, cx));
        div().size_full().flex().child(rail).children(panel)
    }
}

impl Navigation {
    pub fn open_project(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.in_practice(cx) {
            self.pause_practice(cx);
            return self.show_project(path, cx);
        }
        if self.route.project_path() == Some(path) {
            return self.toggle_project_sidebar(cx);
        }
        self.show_project(path, cx);
    }

    pub fn show_project(&mut self, path: &str, cx: &mut Context<Self>) {
        let docked = !self.compact();
        let last = (self.last_items.get(path).cloned().flatten()).filter(|id| {
            self.workstream(id, cx)
                .is_some_and(|w| w.item.project_path == path)
                && (!self.is_lead_workstream(id, cx) || self.holds_ordinary_tab(id, cx))
        });
        let on_board = last.is_none();
        let route = match last {
            Some(id) => Route::workstream(path, &id),
            None => Route::project(path),
        };
        self.go_page(route, cx);
        if self.compact() && self.route.project_path().is_some() {
            self.set_drawer(Some(Drawer::Project));
        }
        if docked {
            self.fold_panel(false, cx);
        }
        if on_board {
            cx.emit(NavEvent::ProjectClicked(path.to_string()));
        }
    }

    pub fn open_lead(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lead = self.lead_for(path, cx);
        let chats = lead.as_ref().is_some_and(|l| l.session_id.is_some())
            || self.keeps_lead_draft(path, cx);
        let main =
            (lead.and_then(|l| l.workstream_id)).filter(|ws| self.is_lead_workstream(ws, cx));
        match main {
            Some(_) if chats && self.route == Route::project(path) => {
                self.open_lead_chat(window, cx)
            }
            Some(ws) => self.show_lead(&ws, None, cx),
            None => self.go(Route::project(path), cx),
        }
        cx.emit(NavEvent::ProjectClicked(path.to_string()));
    }

    pub fn toggle_pin(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.in_practice(cx) {
            return;
        }
        if let Some(at) = self.state.pins.iter().position(|p| p == id) {
            self.state.pins.remove(at);
        } else {
            self.state.pins.push(id.to_string());
        }
        self.save();
        cx.notify();
    }

    fn sitting_lead(&self, workstream: &str, cx: &App) -> Option<String> {
        self.leads
            .read(cx)
            .last()?
            .iter()
            .find(|l| l.workstream_id.as_deref() == Some(workstream))
            .and_then(|l| l.session_id.clone())
    }

    /// The sidebar row dot's activity: `WorkstreamActivityDot`'s open-session and server candidates.
    pub fn row_activity(&self, workstream: &str, cx: &App) -> Option<Activity> {
        let registry = self.sessions.read(cx).last().map_or(&[][..], Vec::as_slice);
        let sitting = self.sitting_lead(workstream, cx);
        let open = (self.tab_views().into_iter())
            .filter_map(SessionTab::of)
            .filter_map(|tab| {
                let model = tab.read(cx).model()?.read(cx);
                let entry = model.entry().filter(|e| {
                    e.workstream_id == workstream
                        && !dashboard::fleet::stale_lead(sitting.as_deref(), model.is_lead(), &e.id)
                })?;
                let goal = (registry.iter())
                    .find(|a| a.session.id == entry.id)
                    .and_then(|a| a.session.goal.as_ref());
                dashboard::fleet::classify(entry, goal)
            })
            .max();
        let server = dashboard::fleet::server_activity(
            registry,
            dashboard::ptys(self, cx),
            workstream,
            sitting.as_deref(),
        );
        let review =
            (self.lead_reviews.read(cx).lead_ask(workstream, cx)).map(|_| Activity::NeedsYou);
        [open, server, review]
            .into_iter()
            .flatten()
            .max_by_key(|a| a.priority())
    }

    pub(crate) fn row_ask(&self, workstream: &str, cx: &App) -> Option<String> {
        let sitting = self.sitting_lead(workstream, cx);
        let sessions: Vec<_> = (self.sessions.read(cx).last().into_iter().flatten())
            .map(|a| &a.session)
            .filter(|s| {
                s.workstream_id == workstream
                    && !dashboard::fleet::stale_lead(sitting.as_deref(), s.lead, &s.id)
            })
            .collect();
        let open = || {
            (self.tab_views().into_iter())
                .filter_map(SessionTab::of)
                .find_map(|tab| {
                    let model = tab.read(cx).model()?.read(cx);
                    model
                        .entry()
                        .filter(|e| {
                            e.workstream_id == workstream
                                && !dashboard::fleet::stale_lead(
                                    sitting.as_deref(),
                                    model.is_lead(),
                                    &e.id,
                                )
                        })
                        .and_then(|e| dashboard::fleet::entry_ask(e, &|id| agent_title(id, cx)))
                })
        };
        let hooked = || {
            (dashboard::ptys(self, cx).iter())
                .filter(|a| a.hooked && a.workstream_id == workstream)
                .find_map(|a| subagents::pty_ask(a.state))
        };
        let listed = || sessions.iter().find_map(|s| subagents::state_ask(s.state));
        let goal = || {
            (sessions.iter().filter_map(|s| s.goal.as_ref())).find_map(dashboard::fleet::goal_ask)
        };
        open()
            .or_else(hooked)
            .or_else(listed)
            .map(|ask| short_ask(&ask))
            .or_else(goal)
            .or_else(|| self.lead_reviews.read(cx).lead_ask(workstream, cx))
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
