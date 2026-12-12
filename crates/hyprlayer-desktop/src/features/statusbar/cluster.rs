//! `SessionControlsCluster.tsx`: the focused chat tab's context meter, permission pill, and model
//! and effort pickers, each opening a `Popover` (ADR-0006) above it, aligned to its right edge.

use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, Anchor, AnyElement, App, Context, Div, Entity, EntityId, FocusHandle,
    FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Subscription, WeakEntity, Window,
};
use gpui_component::popover::Popover;
use gpui_component::tooltip::Tooltip;
use gpui_component::WindowExt as _;
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState};
use hyprlayer_core::{PermissionMode, Stage};
use hyprlayer_models::LeadView;
use hyprlayer_ui::brand::{mark, Brand};
use hyprlayer_ui::button::Variant;
use hyprlayer_ui::dialog::{confirm_footer as footer, sized, Size as DialogSize};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover::{self, popover};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::controls::{
    self, permission_items, permission_short, Choice, Confirm, ContextUse, Controls, Facts, Item,
    Op, Permission, Pick, Picks, Plan, Resolved, Sources,
};
use super::goal_chip::GoalChip;
use super::Drops;
use crate::catalog;
use crate::error::UiError;
use crate::features::goals::permission_label;
use crate::features::session::composer::{Composer, LaunchFor};
use crate::features::session::tab::SessionTab;
use crate::features::session_extras::pty;
use crate::navigation::SettingsSection as Section;
use crate::navigation::{Navigation, Route};
use crate::query::Query;
use crate::services::Services;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    Context,
    Permission,
    Model,
    Effort,
}

/// The cluster's open menu, its open "More models" folds, and the catalogs it reads.
#[derive(Default)]
pub struct ControlsState {
    open: Option<Menu>,
    expanded: HashSet<&'static str>,
    /// The row the keys moved to; `None` sits on the checked row, unhighlighted.
    cursor: Option<String>,
    /// The open menu still owes its first scroll to the checked row.
    fresh: bool,
    scroll: ScrollHandle,
    focus: Option<FocusHandle>,
    claude: Option<Entity<Query<(), ClaudeProbe>>>,
    codex: Option<Entity<Query<(), CodexProbe>>>,
    opencode: Option<Entity<Query<(), OpencodeCatalog>>>,
    /// The chat tab or terminal agent the open menu belongs to.
    owner: Option<String>,
}

impl ControlsState {
    pub fn close(&mut self) {
        self.open = None;
        self.cursor = None;
    }
}

/// Whose controls the cluster shows: a chat tab's, or the focused terminal agent's.
#[derive(Clone)]
enum Target {
    Chat(Entity<SessionTab>),
    Pty,
}

/// What a menu row does, picked by a click or by Enter.
#[derive(Clone, Debug, PartialEq)]
enum Act {
    Pick(Pick),
    More(&'static str),
    Harnesses,
}

/// One row of a keyboard menu, each a direct child of its panel so the cursor can scroll to it.
#[derive(Clone, Debug)]
enum Row {
    Heading(&'static str, Brand),
    /// An empty group's note under its heading, by group key.
    Empty(&'static str, &'static str),
    /// The line above the group it names.
    Separator(&'static str),
    Item {
        id: String,
        item: Item,
        act: Act,
        active: bool,
        grouped: bool,
    },
    More {
        key: &'static str,
        count: usize,
        open: bool,
    },
    Harnesses,
}

impl Row {
    /// `MenuPanel`'s `ITEM`: where the keys can land, and what Enter does there.
    fn stop(&self) -> Option<(String, Act)> {
        match self {
            Self::Item { id, item, act, .. } if item.disabled.is_none() => {
                Some((id.clone(), act.clone()))
            }
            Self::More { key, .. } => Some((format!("status:model:more:{key}"), Act::More(key))),
            Self::Harnesses => Some(("status:model:harnesses".into(), Act::Harnesses)),
            _ => None,
        }
    }

    fn checked(&self) -> bool {
        matches!(self, Self::Item { item, active: true, .. } if item.disabled.is_none())
    }
}

/// A menu's rows, as `OptionMenuList` lays them out.
fn rows(menu: Menu, c: &Controls, expanded: &HashSet<&'static str>) -> Vec<Row> {
    match menu {
        Menu::Permission => {
            let mode = c.permission.map(|p| match p.planning {
                true => PermissionMode::Plan,
                false => p.mode,
            });
            permission_items()
                .into_iter()
                .filter(|(m, _)| c.choices.as_ref().is_none_or(|ch| ch.contains(m)))
                .map(|(m, item)| Row::Item {
                    id: format!("status:permission:{}", m.as_str()),
                    item,
                    act: Act::Pick(Pick::Permission(m)),
                    active: Some(m) == mode,
                    grouped: false,
                })
                .collect()
        }
        Menu::Effort => (c.effort.iter())
            .flat_map(|(choice, items)| {
                items.iter().map(|item| Row::Item {
                    id: format!("status:effort:{}", item.key),
                    item: item.clone(),
                    act: Act::Pick(Pick::Effort(item.key.clone())),
                    active: item.key == choice.active,
                    grouped: false,
                })
            })
            .collect(),
        Menu::Model => {
            let active = c.model.as_ref().map_or("", |m| m.active.as_str());
            let item = |item: &Item| Row::Item {
                id: format!("status:model:{}", item.key),
                item: item.clone(),
                act: Act::Pick(Pick::Model(item.key.clone())),
                active: item.key == active,
                grouped: true,
            };
            let groups = c.groups.iter().enumerate().flat_map(|(i, g)| {
                let open = expanded.contains(g.key) || g.more.iter().any(|m| m.key == active);
                let more = (!g.more.is_empty()).then_some(Row::More {
                    key: g.key,
                    count: g.more.len(),
                    open,
                });
                (i > 0)
                    .then_some(Row::Separator(g.key))
                    .into_iter()
                    .chain([Row::Heading(g.label, g.brand)])
                    .chain(
                        (g.items.is_empty() && g.more.is_empty())
                            .then_some(Row::Empty(g.key, g.empty)),
                    )
                    .chain(g.items.iter().map(&item))
                    .chain(more)
                    .chain(g.more.iter().filter(|_| open).map(&item))
                    .collect::<Vec<_>>()
            });
            groups
                .chain([Row::Separator("harnesses"), Row::Harnesses])
                .collect()
        }
        Menu::Context => Vec::new(),
    }
}

/// `MenuPanel`: the keys start on the checked row, else the first.
fn cursor_at(rows: &[Row], cursor: Option<&str>) -> Option<usize> {
    let stops: Vec<(usize, String, bool)> = (rows.iter().enumerate())
        .filter_map(|(i, r)| r.stop().map(|(id, _)| (i, id, r.checked())))
        .collect();
    popover::roving_start(&stops, |(_, id, _)| Some(id.as_str()) == cursor, |s| s.2)
        .map(|k| stops[k].0)
}

fn divider(t: Tokens) -> Div {
    div().h(zpx(16.)).w(zpx(1.)).flex_none().bg(t.edge)
}

/// The popover's trigger box, which otherwise holds a `min-w-0 shrink` button at its label's width.
/// Floored at the button's padding, gap and chevron, so the chevron never spills onto Effort.
pub(super) fn shrinks() -> gpui::StyleRefinement {
    gpui::StyleRefinement::default()
        .flex()
        .min_w(zpx(30.))
        .flex_shrink_1()
}

/// `MenuSeparator`; held at 1px, since a scrolling column would shrink an empty row to nothing.
fn separator(t: Tokens) -> Div {
    div().flex_none().my(zpx(4.)).h(zpx(1.)).bg(t.edge)
}

fn dot(color: gpui::Hsla) -> Div {
    hyprlayer_ui::dot::dot(color, 6.)
}

fn tip(text: String) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

/// A popover trigger's wrapper that lets a `min-w-0 shrink` button truncate, as in CSS, floored at
/// the goal chip's padding and icon so the icon never spills onto its neighbour.
pub(super) fn shrinking() -> gpui::StyleRefinement {
    gpui::StyleRefinement::default()
        .flex()
        .min_w(zpx(24.))
        .flex_shrink_1()
}

/// `BAR_BUTTON`: 24px, 6px apart and padded, `hover` behind it, half opacity when disabled.
pub(super) fn bar_button(id: &'static str, enabled: bool, hover: gpui::Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h(zpx(24.))
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(6.))
        .px(zpx(6.))
        .rounded(zpx(3.))
        .when(enabled, |el| {
            el.cursor_pointer().hover(move |s| s.bg(hover))
        })
        .when(!enabled, |el| el.opacity(0.5).cursor_not_allowed())
}

/// `meterClasses`: a usage limit is not an error, so nothing is `bad`.
pub(super) fn meter_colors(percent: u32, t: Tokens) -> (gpui::Hsla, gpui::Hsla, FontWeight) {
    match percent {
        100.. => (t.ink, t.ink, FontWeight::SEMIBOLD),
        90.. => (t.warn, t.ink, FontWeight::SEMIBOLD),
        _ => (t.ink_dim, t.ink_dim, FontWeight::NORMAL),
    }
}

/// `UsageMeter`: a label, a 34px bar and the percent.
pub(super) fn usage_meter(label: &'static str, percent: u32, t: Tokens) -> Div {
    let (fill, ink, weight) = meter_colors(percent, t);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(6.))
        .child(div().typed(Type::UiSm).text_color(t.ink_4).child(label))
        .child(
            div()
                .h(zpx(4.))
                .w(zpx(34.))
                .rounded_full()
                .overflow_hidden()
                .bg(t.edge)
                .child(
                    div()
                        .h_full()
                        .w(relative(percent.min(100) as f32 / 100.))
                        .rounded_full()
                        .bg(fill),
                ),
        )
        .child(
            div()
                .typed(Type::UiSm)
                .font_weight(weight)
                .text_color(ink)
                .child(format!("{percent}%")),
        )
}

/// `MenuItem` inside `OptionMenuList`: the current option is ink with a check, not a highlight;
/// `focused` is `focus-visible`, the keys' row.
fn item_row(
    id: String,
    item: &Item,
    active: bool,
    grouped: bool,
    focused: bool,
    t: Tokens,
) -> Stateful<Div> {
    let enabled = item.disabled.is_none();
    let ink = match (enabled, item.danger, item.accent, active) {
        (false, ..) => t.ink_dim.opacity(0.4),
        (true, true, ..) => t.bad,
        (true, _, true, _) => t.accent,
        (true, _, _, true) => t.ink,
        _ => t.ink_dim,
    };
    let hover = if item.danger {
        t.bad.opacity(0.1)
    } else {
        t.panel_2
    };
    let hint = item.hint.clone().map(|h| {
        div()
            .flex_none()
            .when(!enabled && grouped, |el| {
                el.typed(Type::UiSm).text_color(t.ink_dim.opacity(0.7))
            })
            .when(enabled, |el| el.text_color(t.ink_dim))
            .child(h)
    });
    let label = div()
        .when(grouped, |el| el.flex_1().min_w_0().truncate())
        .child(item.label.clone());
    tracked(
        id.clone(),
        div()
            .id(SharedString::from(id))
            .relative()
            .w_full()
            .flex()
            .items_center()
            .gap(zpx(8.))
            .px(zpx(10.))
            .py(zpx(6.))
            .rounded(zpx(3.))
            .typed(Type::Body)
            .text_color(ink)
            .when(enabled, |el| {
                el.cursor_pointer().hover(move |s| s.bg(hover))
            })
            .when(focused, |el| el.bg(hover))
            .when(!enabled, |el| el.opacity(0.5).cursor_not_allowed())
            .when_some(item.disabled.clone(), |el, why| el.tooltip(tip(why)))
            .children(
                item.brand
                    .map(|b| div().flex_none().child(mark(b, Size::Sm))),
            )
            .child(label)
            .children(hint)
            .when(enabled && active, |el| {
                el.child(div().ml_auto().child(icon(Key::Check, Size::Sm)))
            }),
    )
}

/// The stage an unstarted tab launches in.
fn stage_of(tab: &Entity<SessionTab>, cx: &App) -> Stage {
    (tab.read(cx).composer(cx)).map_or(Stage::General, |c| c.read(cx).stage())
}

fn heading(label: &'static str, brand: Brand, t: Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .px(zpx(10.))
        .py(zpx(4.))
        .typed(Type::UiSm)
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.ink_dim.opacity(0.7))
        .child(div().flex_none().child(mark(brand, Size::Sm)))
        .child(label)
}

/// A row that toggles or navigates rather than picks: "More models" and "Harnesses".
fn nav_row(id: String, focused: bool, t: Tokens) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .relative()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .px(zpx(10.))
        .py(zpx(6.))
        .rounded(zpx(3.))
        .typed(Type::Body)
        .text_color(t.ink_dim)
        .cursor_pointer()
        .when(focused, |el| el.bg(t.panel_2))
}

type ControlsRef = WeakEntity<SessionControls>;

fn on_act(
    controls: &ControlsRef,
    tab: &Target,
    act: Act,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) {
    let (controls, tab) = (controls.clone(), tab.clone());
    move |_, window, cx| {
        let _ = controls.update(cx, |this, cx| this.act(&tab, act.clone(), window, cx));
    }
}

fn row_element(
    row: &Row,
    focused: bool,
    controls: &ControlsRef,
    tab: &Target,
    t: Tokens,
) -> AnyElement {
    match row {
        Row::Heading(label, brand) => heading(label, *brand, t).into_any_element(),
        Row::Empty(key, note) => tracked_with(
            || format!("status:model:empty:{key}"),
            div()
                .px(zpx(10.))
                .py(zpx(6.))
                .typed(Type::UiSm)
                .text_color(t.ink_dim.opacity(0.7))
                .child(*note),
        )
        .into_any_element(),
        Row::Separator(above) => {
            tracked_with(|| format!("status:model:separator:{above}"), separator(t))
                .into_any_element()
        }
        Row::Item {
            id,
            item,
            act,
            active,
            grouped,
        } => item_row(id.clone(), item, *active, *grouped, focused, t)
            .when(item.disabled.is_none(), |el| {
                el.on_click(on_act(controls, tab, act.clone()))
            })
            .into_any_element(),
        Row::More { key, count, open } => {
            let id = format!("status:model:more:{key}");
            tracked(
                id.clone(),
                nav_row(id, focused, t)
                    .hover(move |s| s.bg(t.panel_2))
                    .on_click(on_act(controls, tab, Act::More(key)))
                    .child(icon(
                        if *open {
                            Key::ChevronDown
                        } else {
                            Key::ChevronRight
                        },
                        Size::Sm,
                    ))
                    .child(div().flex_1().min_w_0().truncate().child("More models"))
                    .child(
                        div()
                            .ml_auto()
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim.opacity(0.7))
                            .child(count.to_string()),
                    ),
            )
            .into_any_element()
        }
        Row::Harnesses => tracked(
            "status:model:harnesses",
            nav_row("status:model:harnesses".into(), focused, t)
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(on_act(controls, tab, Act::Harnesses))
                .child("Harnesses")
                .child(div().ml_auto().child(icon(Key::ChevronRight, Size::Sm))),
        )
        .into_any_element(),
    }
}

/// What a keyboard menu's panel needs, captured when the cluster renders.
#[cfg_attr(test, derive(Clone))]
struct Panel {
    menu: Menu,
    id: &'static str,
    rows: Vec<Row>,
    cursor: Option<String>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    controls: ControlsRef,
    tab: Target,
}

impl Panel {
    /// `MenuPanel` in a `Popover` panel: it holds focus, and its keys move the cursor and pick.
    fn render(&self, max_h: Option<Pixels>, cx: &App) -> Stateful<Div> {
        let t = tokens(cx);
        let children = self.rows.iter().map(|row| {
            let focused = (row.stop()).is_some_and(|(id, _)| Some(&id) == self.cursor.as_ref());
            row_element(row, focused, &self.controls, &self.tab, t)
        });
        let (controls, tab, menu) = (self.controls.clone(), self.tab.clone(), self.menu);
        // The classic scrollbar's 8px gutter, while the rows overflow.
        let gutter = self.scroll.max_offset().y > Pixels::ZERO;
        tracked_with(
            || format!("{}:menu", self.id),
            popover::panel(cx)
                .id(SharedString::from(format!("{}:menu", self.id)))
                .relative()
                .track_focus(&self.focus)
                .track_scroll(&self.scroll)
                .overflow_y_scroll()
                .when_some(max_h, |el, h| el.max_h(h))
                .when(gutter, |el| el.pr(zpx(12.)))
                // Bottom padding isn't scrolled to, so a spacer holds it. GPUI's extent counts the
                // top padding twice (the probe starts above it) and the 2px border not at all: 2px nets 4.
                .pb_0()
                .on_key_down(move |e: &KeyDownEvent, window, cx| {
                    let m = e.keystroke.modifiers;
                    if m.control || m.platform || m.alt {
                        return;
                    }
                    let key = e.keystroke.key.as_str();
                    let handled = controls
                        .update(cx, |this, cx| this.menu_key(&tab, menu, key, window, cx))
                        .unwrap_or(false);
                    if handled {
                        cx.stop_propagation();
                    }
                })
                .children(children)
                .child(div().flex_none().h(zpx(2.))),
        )
    }
}

/// Shell state synced into `SessionControls` without reading `Navigation` in `new()`.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionControlsProps {
    pub route: Route,
    pub compact: bool,
    pub show_context: bool,
    pub show_effort: bool,
    pub reviewing: bool,
    pub active_view: Option<EntityId>,
    pub lead_main_view: Option<EntityId>,
    pub goal_chip: Option<EntityId>,
    pub tab_activity_rev: u64,
    pub tabs_rev: u64,
}

impl Default for SessionControlsProps {
    fn default() -> Self {
        Self {
            route: Route::Home,
            compact: false,
            show_context: true,
            show_effort: true,
            reviewing: false,
            active_view: None,
            lead_main_view: None,
            goal_chip: None,
            tab_activity_rev: 0,
            tabs_rev: 0,
        }
    }
}

/// Dedicated GPUI view entity for the status bar's session controls (context meter, permission
/// pill, model/effort pickers, goal chip, and PTY restart button). Owns popover open/cursor state
/// and model probe queries so opening or navigating menus notifies only this view.
pub struct SessionControls {
    nav: WeakEntity<Navigation>,
    services: Services,
    leads: Entity<Query<(), Vec<LeadView>>>,
    controls: ControlsState,
    props: SessionControlsProps,
    renders: u64,
    _subscriptions: Vec<Subscription>,
}

impl SessionControls {
    pub(crate) fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        leads: Entity<Query<(), Vec<LeadView>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&services.sessions, |_, _, cx| cx.notify()),
            cx.observe(&services.ptys, |_, _, cx| cx.notify()),
            cx.observe(&services.settings, |_, _, cx| cx.notify()),
            cx.observe(&services.bootstrap, |_, _, cx| cx.notify()),
            cx.observe(&leads, |_, _, cx| cx.notify()),
        ];
        Self {
            nav,
            services,
            leads,
            controls: ControlsState::default(),
            props: SessionControlsProps::default(),
            renders: 0,
            _subscriptions: subscriptions,
        }
    }

    pub fn renders(&self) -> u64 {
        self.renders
    }

    pub(super) fn sync_props(&mut self, props: SessionControlsProps) {
        if self.props != props {
            let switched = self.props.route != props.route
                || self.props.active_view != props.active_view
                || self.props.lead_main_view != props.lead_main_view
                || self.props.reviewing != props.reviewing;
            if switched {
                self.controls.close();
            }
            self.props = props;
        }
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if self.controls.open.is_some() || self.controls.cursor.is_some() {
            self.controls.close();
            cx.notify();
        }
    }

    /// A composer command's pick (`/plan`), made as this cluster's menu makes it.
    pub(crate) fn pick_focused(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((target, _)) = self.target(cx) {
            self.act(&target, Act::Pick(pick), window, cx);
        }
    }

    pub(crate) fn open_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.controls.close();
        self.controls.open = Some(menu);
        self.controls.fresh = true;
        self.controls.scroll = ScrollHandle::new();
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn open_state(&self) -> Option<Menu> {
        self.controls.open
    }

    #[cfg(test)]
    pub(crate) fn step_menu(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.controls.open else {
            return false;
        };
        let Some((target, _)) = self.target(cx) else {
            return false;
        };
        self.menu_key(&target, menu, key, window, cx)
    }

    fn lead_for_session(&self, session_id: &str, cx: &App) -> Option<LeadView> {
        let enabled = self
            .services
            .app_settings(cx)
            .and_then(|s| s.agent_control.lead)
            .is_some_and(|l| l.enabled);
        enabled
            .then(|| {
                self.leads.read(cx).last().and_then(|l| {
                    l.iter()
                        .find(|l| l.session_id.as_deref() == Some(session_id))
                        .cloned()
                })
            })
            .flatten()
    }

    /// None while the review replaces the panes, as Tauri's cluster unmounts with them.
    fn focused_session(nav: &Navigation, cx: &App) -> Option<Entity<SessionTab>> {
        (!crate::features::review::shown(nav))
            .then(|| nav.active_view().or_else(|| nav.lead_main_view(cx)))
            .flatten()
            .and_then(|view| SessionTab::of(&view))
    }

    /// Read once a chat tab is focused, as Tauri's chat pane reads them when it mounts.
    fn want_catalogs(&mut self, cx: &mut Context<Self>) {
        if self.controls.claude.is_none() {
            self.controls.claude = Some(catalog::claude_probe(
                &self.services.connection,
                &self.services.io,
                cx,
            ));
        }
        // `useCodexProbe(codexInstalled)`: no probe until the bootstrap finds codex.
        let codex = (self.services.settings.read(cx).bootstrap.read(cx).last()).is_some_and(|b| {
            (b.binaries.iter())
                .any(|b| b.kind == BinaryKind::Codex && matches!(b.state, BinaryState::Ok))
        });
        if codex && self.controls.codex.is_none() {
            self.controls.codex = Some(catalog::codex_probe(
                &self.services.connection,
                &self.services.io,
                cx,
            ));
        }
        let opencode = self
            .services
            .app_settings(cx)
            .is_some_and(|s| !s.providers.opencode.selected_models.is_empty());
        if opencode && self.controls.opencode.is_none() {
            self.controls.opencode = Some(catalog::opencode_catalog(
                &self.services.connection,
                &self.services.io,
                cx,
            ));
        }
    }

    fn with_facts<R>(
        &self,
        tab: &Entity<SessionTab>,
        stage: Stage,
        cx: &App,
        f: impl FnOnce(&Picks, Facts, Sources) -> R,
    ) -> R {
        let t = tab.read(cx);
        let id = t.session_id();
        let row = id.and_then(|id| {
            let rows = self.services.sessions.read(cx).last()?;
            rows.iter().find(|a| a.session.id == id).map(|a| &a.session)
        });
        let probe = (self.controls.claude.as_ref()).and_then(|q| q.read(cx).last());
        let claude = catalog::claude_models(probe.map(|p| p.models.as_slice()));
        let codex = (self.controls.codex.as_ref())
            .and_then(|q| q.read(cx).last())
            .map_or(&[][..], |p| p.models.as_slice());
        let opencode = (self.controls.opencode.as_ref())
            .and_then(|q| q.read(cx).last())
            .map_or(&[][..], |c| c.providers.as_slice());
        let facts = Facts {
            started: id.is_some(),
            row,
            lead_harness: id
                .and_then(|id| self.lead_for_session(id, cx))
                .map(|lead| lead.session_harness.unwrap_or(lead.harness)),
            entry: t.model().and_then(|m| m.read(cx).entry()),
            stage,
        };
        let settings = self.services.app_settings(cx);
        let bootstrap = self.services.settings.read(cx).bootstrap.read(cx).last();
        let sources = Sources {
            settings: settings.as_ref(),
            claude: &claude,
            codex,
            opencode,
            binaries: bootstrap.map_or(&[][..], |b| b.binaries.as_slice()),
        };
        f(t.picks(), facts, sources)
    }

    fn resolve_for(&self, tab: &Entity<SessionTab>, cx: &App) -> Resolved {
        self.with_facts(tab, stage_of(tab, cx), cx, controls::resolve)
    }

    /// The focused chat tab, else the focused terminal agent.
    fn target_in(nav: &Navigation, cx: &App) -> Option<(Target, String)> {
        match Self::focused_session(nav, cx) {
            Some(tab) => Some((
                Target::Chat(tab.clone()),
                format!("chat:{}", tab.entity_id()),
            )),
            None => pty::focused(nav, cx).map(|f| (Target::Pty, f.key())),
        }
    }

    fn target(&self, cx: &App) -> Option<(Target, String)> {
        let nav = self.nav.upgrade()?;
        Self::target_in(nav.read(cx), cx)
    }

    fn claude_catalog(&self, cx: &App) -> Vec<catalog::ModelOption> {
        let probe = (self.controls.claude.as_ref()).and_then(|q| q.read(cx).last());
        catalog::claude_models(probe.map(|p| p.models.as_slice()))
    }

    /// `PtySessionControls`' snapshot, over the catalogs the chat cluster reads.
    pub fn pty_controls(&self, f: &pty::Focused, cx: &App) -> Controls {
        let claude = self.claude_catalog(cx);
        let codex = (self.controls.codex.as_ref())
            .and_then(|q| q.read(cx).last())
            .map_or(&[][..], |p| p.models.as_slice());
        let settings = self.services.app_settings(cx);
        let providers = settings.as_ref().map(|s| &s.providers);
        let catalogs = pty::Catalogs {
            claude: &claude,
            visible: providers.and_then(|p| p.claude.visible_models.as_deref()),
            codex,
            selected_codex: providers.map_or(&[][..], |p| p.codex.selected_models.as_slice()),
        };
        pty::controls(f, catalogs)
    }

    fn controls_for_in(&self, target: &Target, nav: &Navigation, cx: &App) -> Option<Controls> {
        match target {
            Target::Chat(tab) => Some(self.resolve_for(tab, cx).controls),
            Target::Pty => pty::focused(nav, cx).map(|f| self.pty_controls(&f, cx)),
        }
    }

    fn controls_for(&self, target: &Target, cx: &App) -> Option<Controls> {
        match target {
            Target::Chat(tab) => Some(self.resolve_for(tab, cx).controls),
            Target::Pty => {
                let nav = self.nav.upgrade()?;
                pty::focused(nav.read(cx), cx).map(|f| self.pty_controls(&f, cx))
            }
        }
    }

    /// The goal chip, while the focused session has a goal.
    fn goal_chip_in(
        nav: &Navigation,
        tab: &Entity<SessionTab>,
        cx: &App,
    ) -> Option<Entity<GoalChip>> {
        let session = tab.read(cx).session_id()?;
        let chip = &nav.goal.as_ref()?.chip;
        (chip.read(cx).shows(cx) && chip.read(cx).session(cx) == session).then(|| chip.clone())
    }

    pub fn dump(&self, nav: &Navigation, cx: &App) -> Value {
        let Some((target, _)) = Self::target_in(nav, cx) else {
            return Value::Null;
        };
        let Some(c) = self.controls_for_in(&target, nav, cx) else {
            return Value::Null;
        };
        let mut dump = c.dump();
        dump["open"] = json!(self.controls.open.map(|m| format!("{m:?}").to_lowercase()));
        dump["cursor"] = json!(self.controls.open.and_then(|m| {
            let rows = rows(m, &c, &self.controls.expanded);
            let at = cursor_at(&rows, self.controls.cursor.as_deref())?;
            rows[at].stop().map(|(id, _)| id)
        }));
        let probes = [
            ("claude", self.controls.claude.is_some()),
            ("codex", self.controls.codex.is_some()),
            ("opencode", self.controls.opencode.is_some()),
        ];
        dump["probes"] = json!(probes
            .iter()
            .filter_map(|(name, read)| read.then_some(*name))
            .collect::<Vec<_>>());
        let Target::Chat(tab) = target else {
            return dump;
        };
        if let Some(lead) = tab
            .read(cx)
            .session_id()
            .and_then(|sid| self.lead_for_session(sid, cx))
        {
            dump["leadHarness"] = json!(lead.harness.as_str());
        }
        dump["goal"] =
            Self::goal_chip_in(nav, &tab, cx).map_or(Value::Null, |c| c.read(cx).dump(cx));
        dump
    }

    /// The cluster's items, rendered flat in the status bar so only the model's label truncates.
    pub(super) fn render_items(
        &mut self,
        nav: &Navigation,
        cx: &mut Context<Self>,
    ) -> Option<Vec<AnyElement>> {
        self.renders += 1;
        let Some((target, owner)) = Self::target_in(nav, cx) else {
            self.controls.owner = None;
            return None;
        };
        if self.controls.owner.as_ref() != Some(&owner) {
            self.controls.close();
            self.controls.owner = Some(owner);
        }
        if self.controls.focus.is_none() {
            self.controls.focus = Some(cx.focus_handle());
        }
        let goal = match &target {
            Target::Chat(tab) => {
                self.want_catalogs(cx);
                // A relaunched tab's picks are on its spec; its start reads them through the launch.
                let (unpicked, composer) =
                    (tab.read(cx).picks().is_empty(), tab.read(cx).composer(cx));
                if let Some(composer) = composer.filter(|c| !unpicked && !c.read(cx).has_launch()) {
                    self.wire_launch(tab, &composer, cx);
                }
                Self::goal_chip_in(nav, tab, cx)
            }
            Target::Pty => {
                let reporting = pty::focused(nav, cx).and_then(|f| f.reporting());
                self.want_pty_catalog(reporting, cx);
                None
            }
        };
        let c = self.controls_for_in(&target, nav, cx)?;
        // `useMenuOpen`: a menu whose button is disabled closes for good.
        let enabled = |m: Menu| match m {
            Menu::Context => true,
            Menu::Permission => c.interactive || c.choices.is_some(),
            Menu::Model | Menu::Effort => c.interactive,
        };
        if self.controls.open.is_some_and(|m| !enabled(m)) {
            self.controls.close();
        }
        if let Some(menu) = self.controls.open.filter(|_| self.controls.fresh) {
            let rows = rows(menu, &c, &self.controls.expanded);
            if let Some(at) = cursor_at(&rows, None) {
                self.controls.scroll.scroll_to_item(at);
            }
            self.controls.fresh = false;
        }
        let t = tokens(cx);
        let context = (c.context)
            .filter(|_| self.props.show_context)
            .map(|u| self.context_meter(u, cx));
        let permission = (c.permission).map(|p| self.permission_pill(p, &c, &target, cx));
        let model = (c.model.as_ref()).map(|m| self.model_picker(m, &c, &target, cx));
        let effort = (c.effort.as_ref())
            .filter(|_| self.props.show_effort)
            .map(|(choice, _)| self.effort_picker(choice, &c, &target, cx));
        let restart = c.restart.then(|| self.restart_button(cx));
        // Model and effort read as one setting, so effort pulls in over the bar's gap.
        let paired = model.map(|m| {
            let effort =
                effort.map(|e| div().flex_none().ml(zpx(-12.)).child(e).into_any_element());
            std::iter::once(m).chain(effort)
        });
        let ruled = |el: AnyElement| [divider(t).into_any_element(), el];
        Some(
            (context.into_iter())
                .flat_map(|meter| [meter, divider(t).into_any_element()])
                .chain(permission)
                .chain(paired.into_iter().flatten())
                .chain(
                    goal.into_iter()
                        .flat_map(|chip| ruled(chip.into_any_element())),
                )
                .chain(restart.into_iter().flat_map(ruled))
                .collect(),
        )
    }

    /// `useClaudeProbe(reports && claude)`, `useCodexProbe(reports && codex)`.
    fn want_pty_catalog(
        &mut self,
        harness: Option<hyprlayer_core::Harness>,
        cx: &mut Context<Self>,
    ) {
        match harness {
            Some(hyprlayer_core::Harness::Claude) if self.controls.claude.is_none() => {
                self.controls.claude = Some(catalog::claude_probe(
                    &self.services.connection,
                    &self.services.io,
                    cx,
                ));
            }
            Some(hyprlayer_core::Harness::Codex) if self.controls.codex.is_none() => {
                self.controls.codex = Some(catalog::codex_probe(
                    &self.services.connection,
                    &self.services.io,
                    cx,
                ));
            }
            _ => {}
        }
    }

    /// `RestartButton`: a terminal agent's relaunch, keeping what it reported.
    fn restart_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        tracked(
            "status:restart",
            // `enabled:hover:bg-panel-2` and `hover:text-ink` in one style, since a div takes one hover.
            bar_button("status:restart", false, t.panel_2)
                .opacity(1.)
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .w(zpx(26.))
                .px_0()
                .justify_center()
                .text_color(t.ink_dim)
                .tooltip(tip("Restart".into()))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(f) = this
                        .nav
                        .upgrade()
                        .and_then(|n| pty::focused(n.read(cx), cx))
                    {
                        pty::restart(&f, cx);
                    }
                }))
                .child(icon(Key::Retry, Size::Sm)),
        )
        .into_any_element()
    }

    /// The content draws its own `popover::panel`, so the panel's border box is what the menu caps.
    pub(super) fn menu(
        &self,
        menu: Menu,
        id: &'static str,
        trigger: Stateful<Div>,
        focus: Option<&FocusHandle>,
        cx: &Context<Self>,
    ) -> Popover {
        let controls = cx.weak_entity();
        popover(SharedString::from(format!("{id}:popover")))
            .anchor(Anchor::BottomRight)
            .appearance(false)
            .open(self.controls.open == Some(menu))
            .on_open_change(move |open, _, cx| {
                let _ = controls.update(cx, |this, cx| {
                    this.controls.close();
                    this.controls.open = open.then_some(menu);
                    this.controls.fresh = *open;
                    if *open {
                        this.controls.scroll = ScrollHandle::new();
                    }
                    cx.notify();
                });
            })
            .when_some(focus, |p, focus| p.track_focus(focus))
            .trigger(popover::trigger(trigger))
    }

    fn menu_panel(
        &self,
        menu: Menu,
        id: &'static str,
        c: &Controls,
        tab: &Target,
        cx: &Context<Self>,
    ) -> Panel {
        Panel {
            menu,
            id,
            rows: rows(menu, c, &self.controls.expanded),
            cursor: self.controls.cursor.clone(),
            focus: (self.controls.focus.clone()).unwrap_or_else(|| cx.focus_handle()),
            scroll: self.controls.scroll.clone(),
            controls: cx.weak_entity(),
            tab: tab.clone(),
        }
    }

    fn act(&mut self, target: &Target, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        match (act, target) {
            (Act::Pick(pick), Target::Chat(tab)) => self.pick(tab, pick, window, cx),
            (Act::Pick(pick), Target::Pty) => self.pty_pick(pick, window, cx),
            (Act::More(key), _) => {
                if !self.controls.expanded.remove(key) {
                    self.controls.expanded.insert(key);
                }
                cx.notify();
            }
            (Act::Harnesses, Target::Chat(_)) => {
                self.controls.close();
                cx.notify();
                let nav = self.nav.clone();
                window.defer(cx, move |_, cx| {
                    let _ = nav.update(cx, |n, cx| n.open_settings(Section::Harnesses, None, cx));
                });
            }
            // `openHarnessSettings` is a no-op for a terminal agent; the menu only closes.
            (Act::Harnesses, Target::Pty) => {
                self.controls.close();
                cx.notify();
            }
        }
    }

    fn pty_pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        self.controls.close();
        cx.notify();
        let Some(f) = self
            .nav
            .upgrade()
            .and_then(|n| pty::focused(n.read(cx), cx))
        else {
            return;
        };
        f.refocus(window, cx);
        let catalog = self.claude_catalog(cx);
        pty::pick(&f, pick, &catalog, cx);
    }

    /// `MenuPanel`'s keys: arrows move without wrapping, Home and End jump, Enter and Space pick.
    fn menu_key(
        &mut self,
        tab: &Target,
        menu: Menu,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(c) = self.controls_for(tab, cx) else {
            return false;
        };
        let rows = rows(menu, &c, &self.controls.expanded);
        let Some(at) = cursor_at(&rows, self.controls.cursor.as_deref()) else {
            return false;
        };
        let stops: Vec<usize> = (0..rows.len())
            .filter(|&i| rows[i].stop().is_some())
            .collect();
        let from = stops.iter().position(|&i| i == at).unwrap_or_default();
        if matches!(key, "enter" | "space") {
            if let Some((id, act)) = rows[at].stop() {
                self.controls.cursor = Some(id);
                self.act(tab, act, window, cx);
            }
            return true;
        }
        let Some(to) = popover::roving_step(from, stops.len(), key) else {
            return false;
        };
        self.controls.cursor = rows[stops[to]].stop().map(|(id, _)| id);
        // Home and End show the panel's 4px padding past the first and last rows.
        match key {
            "home" => self.controls.scroll.set_offset(gpui::Point::default()),
            "end" => self.controls.scroll.scroll_to_bottom(),
            _ => self.controls.scroll.scroll_to_item(stops[to]),
        }
        cx.notify();
        true
    }

    fn context_meter(&self, usage: ContextUse, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let percent = usage.percent();
        let (fill, ..) = meter_colors(percent, t);
        let tokens_label = format!(
            "{} / {}",
            crate::format::format_tokens(usage.tokens),
            crate::format::format_tokens(usage.window)
        );
        let trigger = tracked(
            "status:ctx",
            bar_button("status:ctx", true, t.panel_2)
                .px(zpx(4.))
                .when(self.controls.open != Some(Menu::Context), |el| {
                    el.tooltip(tip(format!("Context {tokens_label}")))
                })
                .child(usage_meter("ctx", percent, t)),
        );
        let pop = self.menu(Menu::Context, "status:ctx", trigger, None, cx);
        if self.controls.open != Some(Menu::Context) {
            return pop.into_any_element();
        }
        let used = usage.used();
        let line = move |label: &'static str, value: String| {
            div()
                .flex()
                .justify_between()
                .child(div().text_color(t.ink_dim).child(label))
                .child(div().text_color(t.ink).child(value))
        };
        pop.content(move |_, _, cx| {
            tracked(
                "status:ctx:popover",
                popover::panel(cx)
                    .relative()
                    .w(zpx(256.))
                    .p(zpx(12.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .justify_between()
                            .child(
                                div()
                                    .typed(Type::Body)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.ink)
                                    .child("Context"),
                            )
                            .child(
                                div()
                                    .typed(Type::Meta)
                                    .text_color(t.ink_dim)
                                    .child(tokens_label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .mt(zpx(8.))
                            .h(zpx(6.))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(t.edge)
                            .child(div().h_full().w(relative(used)).rounded_full().bg(fill)),
                    )
                    .child(
                        div()
                            .mt(zpx(10.))
                            .flex()
                            .flex_col()
                            .gap(zpx(4.))
                            .typed(Type::Ui)
                            .child(line("Used", format!("{:.1}%", used * 100.)))
                            .child(line("Free space", format!("{:.1}%", (1. - used) * 100.))),
                    ),
            )
        })
        .into_any_element()
    }

    fn permission_pill(
        &self,
        permission: Permission,
        c: &Controls,
        tab: &Target,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let mode = if permission.planning {
            PermissionMode::Plan
        } else {
            permission.mode
        };
        let enabled = (c.interactive || c.choices.is_some()) && !permission.planning;
        let name = format!("Permission mode: {}", permission_label(mode));
        let title = if permission.planning {
            format!("{name}, until the agent finishes planning")
        } else {
            name
        };
        let danger = mode == PermissionMode::BypassPermissions;
        let trigger = tracked(
            "status:permission",
            bar_button("status:permission", enabled, t.edge)
                .px(zpx(8.))
                .bg(t.accent_soft)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink)
                .when(self.controls.open != Some(Menu::Permission), |el| {
                    el.tooltip(tip(title))
                })
                .child(dot(if danger { t.bad } else { t.ink }))
                .child(permission_short(mode)),
        );
        if !enabled {
            return trigger.into_any_element();
        }
        let panel = (self.controls.open == Some(Menu::Permission))
            .then(|| self.menu_panel(Menu::Permission, "status:permission", c, tab, cx));
        let pop = self
            .menu(
                Menu::Permission,
                "status:permission",
                trigger,
                self.controls.focus.as_ref(),
                cx,
            )
            .min_w(zpx(176.));
        match panel {
            Some(panel) => pop.content(move |_, _, cx| panel.render(None, cx)),
            None => pop,
        }
        .into_any_element()
    }

    fn model_picker(
        &self,
        model: &Choice,
        c: &Controls,
        tab: &Target,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let trigger = tracked(
            "status:model",
            bar_button("status:model", c.interactive, t.panel_2)
                .min_w_0()
                .flex_shrink_1()
                // `compact && "max-w-32"`: below 640 the bar gives the model 128px.
                .when(self.props.compact, |el| el.max_w(zpx(128.)))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .when(self.controls.open != Some(Menu::Model), |el| {
                    el.tooltip(tip(format!("Model: {}", model.label)))
                })
                .child(div().min_w_0().truncate().child(model.label.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_4)
                        .child(icon(Key::ChevronDown, Size::Xs)),
                ),
        );
        if !c.interactive {
            return trigger.into_any_element();
        }
        let panel = (self.controls.open == Some(Menu::Model))
            .then(|| self.menu_panel(Menu::Model, "status:model", c, tab, cx));
        let pop = self
            .menu(
                Menu::Model,
                "status:model",
                trigger,
                self.controls.focus.as_ref(),
                cx,
            )
            .trigger_style(shrinks())
            .min_w(zpx(176.))
            .max_w(zpx(352.));
        match panel {
            // `max-h-[60vh]` on the panel's border box, which scrolls whole.
            Some(panel) => pop.content(move |_, window, cx| {
                panel.render(Some(window.viewport_size().height * 0.6), cx)
            }),
            None => pop,
        }
        .into_any_element()
    }

    fn effort_picker(
        &self,
        effort: &Choice,
        c: &Controls,
        tab: &Target,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let trigger = tracked(
            "status:effort",
            bar_button("status:effort", c.interactive, t.panel_2)
                .pl(zpx(4.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .when(self.controls.open != Some(Menu::Effort), |el| {
                    el.tooltip(tip(format!("Reasoning effort: {}", effort.label)))
                })
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Usage, Size::Xs)),
                )
                .child(div().whitespace_nowrap().child(effort.label.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_4)
                        .child(icon(Key::ChevronDown, Size::Xs)),
                ),
        );
        if !c.interactive {
            return trigger.into_any_element();
        }
        let panel = (self.controls.open == Some(Menu::Effort))
            .then(|| self.menu_panel(Menu::Effort, "status:effort", c, tab, cx));
        let pop = self
            .menu(
                Menu::Effort,
                "status:effort",
                trigger,
                self.controls.focus.as_ref(),
                cx,
            )
            .min_w(zpx(160.));
        match panel {
            Some(panel) => pop.content(move |_, _, cx| panel.render(None, cx)),
            None => pop,
        }
        .into_any_element()
    }

    fn pick(
        &mut self,
        tab: &Entity<SessionTab>,
        pick: Pick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.controls.close();
        cx.notify();
        // The menu took focus with it; the tab's composer gets it back, and a confirm returns it there.
        if let Some(composer) = tab.read(cx).composer(cx) {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
        let plan = self.with_facts(tab, stage_of(tab, cx), cx, |picks, facts, sources| {
            controls::resolve(picks, facts, sources).plan(picks, facts, pick)
        });
        let Some(plan) = plan else {
            return;
        };
        match plan.confirm.clone() {
            None => self.apply(tab, plan, cx),
            Some(confirm) => self.confirm(tab.clone(), plan, confirm, window, cx),
        }
    }

    /// The app's own dialog, never a native alert.
    fn confirm(
        &mut self,
        tab: Entity<SessionTab>,
        plan: Plan,
        confirm: Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let controls = cx.weak_entity();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let (controls, tab, plan) = (controls.clone(), tab.clone(), plan.clone());
            let go = move |window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let _ = controls.update(cx, |this, cx| this.apply(&tab, plan.clone(), cx));
            };
            sized(dialog, DialogSize::Md, window)
                .title(confirm.title)
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(tokens(cx).ink_dim)
                        .child(confirm.message.clone()),
                )
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "status:confirm",
                    confirm.action,
                    Variant::Primary,
                    go,
                    cx,
                ))
        });
    }

    fn apply(&mut self, tab: &Entity<SessionTab>, plan: Plan, cx: &mut Context<Self>) {
        tab.update(cx, |t, cx| t.set_picks(plan.picks, cx));
        let (model, composer, id) = {
            let t = tab.read(cx);
            let id = t.session_id().map(str::to_string);
            (t.model().cloned(), t.composer(cx), id)
        };
        if let Some(composer) = composer {
            self.wire_launch(tab, &composer, cx);
        }
        match (plan.op, id, model) {
            (Some(Op::Permission { mode, in_place }), _, Some(model)) => {
                model.update(cx, |m, cx| m.apply_permission_mode(mode, in_place, cx))
            }
            (Some(Op::ClaudeModel { flag, effort, mode }), _, Some(model)) => {
                model.update(cx, |m, cx| m.apply_model(flag, effort, mode, cx))
            }
            (Some(Op::Model(model)), Some(id), _) => self.services.call(
                move |c| async move { c.set_session_model(id, Some(model)).await },
                Self::wrote,
                cx,
            ),
            (Some(Op::Effort(effort)), Some(id), _) => self.services.call(
                move |c| async move { c.set_session_effort(id, effort).await },
                Self::wrote,
                cx,
            ),
            _ => {}
        }
        cx.notify();
    }

    /// The tab's next start, now or after a clear, runs on its picks as they are then.
    fn wire_launch(
        &self,
        tab: &Entity<SessionTab>,
        composer: &Entity<Composer>,
        cx: &mut Context<Self>,
    ) {
        let (controls, weak) = (cx.weak_entity(), tab.downgrade());
        let launch: LaunchFor = Rc::new(move |stage, cx: &App| {
            let tab = weak.upgrade()?;
            let controls = controls.upgrade()?;
            let launch = controls
                .read(cx)
                .with_facts(&tab, stage, cx, |p, f, s| controls::resolve(p, f, s).launch);
            Some(launch)
        });
        composer.update(cx, |c, _| c.set_launch(launch));
    }

    fn wrote(&mut self, result: Result<(), UiError>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => self.services.sessions.update(cx, |q, cx| q.invalidate(cx)),
            Err(e) => {
                let _ = self.nav.update(cx, |n, cx| n.fail(&e, cx));
            }
        }
    }
}

impl Navigation {
    pub(crate) fn session_controls_props(&self, cx: &App) -> SessionControlsProps {
        SessionControlsProps {
            route: self.route.clone(),
            compact: self.compact(),
            show_context: self.bar_shows(Drops::Context),
            show_effort: self.bar_shows(Drops::Effort),
            reviewing: crate::features::review::shown(self),
            active_view: self.active_view().map(|v| v.entity_id()),
            lead_main_view: self.lead_main_view(cx).map(|v| v.entity_id()),
            goal_chip: self.goal.as_ref().map(|g| g.chip.entity_id()),
            tab_activity_rev: self.tab_activity_rev,
            tabs_rev: self.tabs_rev,
        }
    }

    pub fn pty_controls(&self, f: &pty::Focused, cx: &App) -> Controls {
        self.session_controls.read(cx).pty_controls(f, cx)
    }

    pub fn controls_dump(&self, cx: &App) -> Value {
        self.session_controls.read(cx).dump(self, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status_controls::{Group, NOT_INSTALLED, NO_MODELS};
    use gpui::{px, Render};

    fn group(key: &'static str, items: Vec<Item>, empty: &'static str) -> Group {
        Group {
            key,
            label: key,
            brand: Brand::Claude,
            items,
            more: Vec::new(),
            empty,
        }
    }

    /// A harness with nothing to list says why under its heading rather than showing a bare one.
    #[test]
    fn an_empty_group_says_why_under_its_heading() {
        let controls = Controls {
            harness: None,
            interactive: true,
            context: None,
            permission: None,
            choices: None,
            model: None,
            groups: vec![
                group("claude", vec![Item::new("claude:opus", "Opus")], NO_MODELS),
                group("codex", Vec::new(), NOT_INSTALLED),
                group("opencode", Vec::new(), NO_MODELS),
            ],
            effort: None,
            restart: false,
        };
        let notes: Vec<(&str, &str)> = rows(Menu::Model, &controls, &HashSet::new())
            .iter()
            .filter_map(|r| match r {
                Row::Empty(key, note) => Some((*key, *note)),
                _ => None,
            })
            .collect();
        assert_eq!(
            notes,
            [("codex", "Not installed"), ("opencode", "No models")]
        );
    }

    /// The model menu of ad23's captures 08 and 09: claude's catalog with More models open,
    /// codex's and OpenCode's, then Harnesses.
    fn full_catalog() -> Controls {
        let items = |key: &str, n: usize| {
            (0..n)
                .map(|i| Item::new(format!("{key}:m{i}"), format!("{key} {i}")))
                .collect::<Vec<_>>()
        };
        Controls {
            harness: None,
            interactive: true,
            context: None,
            permission: None,
            choices: None,
            model: None,
            groups: vec![
                Group {
                    more: items("claude-more", 5),
                    ..group("claude", items("claude", 14), NO_MODELS)
                },
                group("codex", items("codex", 8), NO_MODELS),
                group("opencode", items("opencode", 10), NO_MODELS),
            ],
            effort: None,
            restart: false,
        }
    }

    /// The status bar's model menu as `SessionControls::menu` places it: a popover over the right
    /// end of a 32px bar, its panel capped at 60% of the window, over a pane that scrolls too.
    struct PickerHost {
        panel: Panel,
        behind: ScrollHandle,
    }

    impl Render for PickerHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let panel = self.panel.clone();
            let rows = (0..200).map(|i| div().h(px(24.)).child(format!("transcript {i}")));
            div()
                .size_full()
                .flex()
                .flex_col()
                .bg(tokens(cx).surface)
                .child(
                    div()
                        .id("behind")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.behind)
                        .children(rows),
                )
                .child(
                    div().h(px(32.)).flex().justify_end().child(
                        popover("status:model:popover")
                            .anchor(Anchor::BottomRight)
                            .appearance(false)
                            .open(true)
                            .trigger(popover::trigger(
                                div().id("status:model").w(px(80.)).h(px(24.)),
                            ))
                            .content(move |_, window, cx| {
                                panel.render(Some(window.viewport_size().height * 0.6), cx)
                            }),
                    ),
                )
        }
    }

    fn picker(
        height: f32,
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<PickerHost>, &mut gpui::VisualTestContext) {
        cx.update(crate::shell::init);
        let look = crate::appearance::look(
            crate::appearance::ThemeMode::Dark,
            hyprlayer_ui::theme::Mode::Dark,
            None,
        );
        cx.update(|cx| hyprlayer_ui::theme::install(look.mode, look.tokens, cx));
        let expanded: HashSet<&'static str> = ["claude"].into();
        let (host, vcx) = cx.add_window_view(|_, cx| PickerHost {
            panel: Panel {
                menu: Menu::Model,
                id: "status:model",
                rows: rows(Menu::Model, &full_catalog(), &expanded),
                cursor: None,
                focus: cx.focus_handle(),
                scroll: ScrollHandle::new(),
                controls: WeakEntity::new_invalid(),
                tab: Target::Pty,
            },
            behind: ScrollHandle::new(),
        });
        vcx.simulate_resize(gpui::size(px(1600.), px(height)));
        vcx.run_until_parked();
        (host, vcx)
    }

    fn wheel(vcx: &mut gpui::VisualTestContext, at: gpui::Point<Pixels>, lines: f32) {
        vcx.simulate_event(gpui::ScrollEvent {
            position: at,
            delta: gpui::ScrollDelta::Lines(gpui::point(0., lines)),
            ..gpui::ScrollEvent::default()
        });
        vcx.run_until_parked();
    }

    /// Captures 08 and 09 showed the menu at a 1300px window with OpenCode's group below the fold.
    /// The panel stays inside 60% of the window, above the bar, and the wheel anywhere over it,
    /// the composer's strip included, scrolls it to the last row and back.
    #[gpui::test]
    fn the_wheel_scrolls_the_model_menu_through_the_whole_catalog(cx: &mut gpui::TestAppContext) {
        for height in [1300., 900., 620.] {
            let (host, vcx) = picker(height, cx);
            let (scroll, behind) =
                host.read_with(vcx, |h, _| (h.panel.scroll.clone(), h.behind.clone()));
            let panel = scroll.bounds();
            assert!(
                panel.size.height <= px(height * 0.6 + 1.),
                "{height}: the panel is {:?} tall",
                panel.size.height
            );
            assert!(
                panel.bottom() <= px(height - 32.),
                "{height}: {panel:?} runs into the bar"
            );
            let max = scroll.max_offset().y;
            assert!(max > Pixels::ZERO, "{height}: the catalog overflows");
            let behind_before = behind.offset().y;
            for at in [
                panel.center(),
                panel.bottom_left() + gpui::point(px(20.), px(-8.)),
            ] {
                scroll.set_offset(gpui::Point::default());
                for _ in 0..200 {
                    wheel(vcx, at, -3.);
                }
                assert_eq!(
                    scroll.offset().y,
                    -max,
                    "{height}: the wheel at {at:?} reaches the end"
                );
                for _ in 0..200 {
                    wheel(vcx, at, 3.);
                }
                assert_eq!(scroll.offset().y, Pixels::ZERO, "{height}: and comes back");
            }
            assert_eq!(
                behind.offset().y,
                behind_before,
                "{height}: the pane behind stays put"
            );
        }
    }
}
