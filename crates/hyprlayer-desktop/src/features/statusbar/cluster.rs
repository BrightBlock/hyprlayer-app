//! `SessionControlsCluster.tsx`: the focused chat tab's context meter, permission pill, and model
//! and effort pickers, each opening a `Popover` (ADR-0006) above it, aligned to its right edge.

use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, Context, Div, Entity, EntityId, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, ScrollHandle,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity,
    Window, div, relative,
};
use gpui_component::WindowExt as _;
use gpui_component::popover::Popover;
use gpui_component::tooltip::Tooltip;
use hyprlayer_core::antigravity::AntigravityProbe;
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState};
use hyprlayer_core::{PermissionMode, Stage};
use hyprlayer_models::LeadView;
use hyprlayer_ui::brand::{Brand, mark};
use hyprlayer_ui::button::Variant;
use hyprlayer_ui::dialog::{Size as DialogSize, confirm_footer as footer, sized};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::popover::{self, popover};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{tip as tracked_tip, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::Drops;
use super::breakdown::{Breakdown, Sheet};
use super::controls::{
    self, Choice, Confirm, ContextUse, Controls, Facts, Item, Op, Permission, Pick, Picks, Plan,
    Resolved, Sources, permission_items, permission_short,
};
use super::goal_chip::GoalChip;
use crate::catalog;
use crate::error::UiError;
use crate::features::goals::permission_label;
use crate::features::session::composer::{Composer, ComposerLaunch, LaunchFor};
use crate::features::session::tab::SessionTab;
use crate::features::session_extras::pty;
use crate::navigation::SettingsSection as Section;
use crate::navigation::toast::{Toast, Tone};
use crate::navigation::{Navigation, Route};
use crate::query::Query;
use crate::services::Services;
use crate::status_controls::Menu;
use hyprlayer_core::settings::LeadSettings;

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
    antigravity: Option<Entity<Query<(), AntigravityProbe>>>,
    opencode: Option<Entity<Query<(), OpencodeCatalog>>>,
    /// The chat tab or terminal agent the open menu belongs to.
    owner: Option<String>,
    breakdown: Option<Breakdown>,
}

impl ControlsState {
    pub fn close(&mut self) {
        self.open = None;
        self.cursor = None;
        self.breakdown = None;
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
pub(super) fn shrinks(protect_model: bool) -> gpui::StyleRefinement {
    if protect_model {
        gpui::StyleRefinement::default().flex().flex_none()
    } else {
        gpui::StyleRefinement::default()
            .flex()
            .min_w(zpx(30.))
            .flex_shrink_1()
    }
}

/// `MenuSeparator`; held at 1px, since a scrolling column would shrink an empty row to nothing.
pub(super) fn separator(t: Tokens) -> Div {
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
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + use<> {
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
    pub protect_model: bool,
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
            protect_model: false,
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

fn model_text(model: &Choice) -> (String, bool) {
    if !model.label.is_empty() {
        return (model.label.clone(), true);
    }
    // WHY: an unread name holds the width of `Opus 5.6`, so nothing beside it moves as it lands.
    let key = model.active.rsplit(':').next().unwrap_or_default();
    let family = key.split('-').next().unwrap_or_default();
    (format!("{family} 0.0"), false)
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

    fn focused_session(nav: &Navigation, cx: &App) -> Option<Entity<SessionTab>> {
        (!crate::features::review::shown(nav))
            .then(|| nav.active_view().or_else(|| nav.lead_main_view(cx)))
            .flatten()
            .and_then(|view| SessionTab::of(&view))
    }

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
        let antigravity = self.services.connection.read(cx).antigravity_supported()
            && (self.services.settings.read(cx).bootstrap.read(cx).last()).is_some_and(|b| {
                (b.binaries.iter()).any(|b| {
                    b.kind == BinaryKind::Antigravity && matches!(b.state, BinaryState::Ok)
                })
            });
        if antigravity && self.controls.antigravity.is_none() {
            self.controls.antigravity = Some(catalog::antigravity_probe(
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
        self.with_session_facts(tab.read(cx), stage, cx, f)
    }

    fn with_session_facts<R>(
        &self,
        tab: &SessionTab,
        stage: Stage,
        cx: &App,
        f: impl FnOnce(&Picks, Facts, Sources) -> R,
    ) -> R {
        let id = tab.session_id();
        let row = id
            .and_then(|id| {
                let rows = self.services.sessions.read(cx).last()?;
                rows.iter().find(|a| a.session.id == id).map(|a| &a.session)
            })
            .or_else(|| tab.session_row());
        let probe = (self.controls.claude.as_ref()).and_then(|q| q.read(cx).last());
        let claude = catalog::claude_models(probe.map(|p| p.models.as_slice()));
        let codex = (self.controls.codex.as_ref())
            .and_then(|q| q.read(cx).last())
            .map_or(&[][..], |p| p.models.as_slice());
        let antigravity = (self.controls.antigravity.as_ref())
            .and_then(|q| q.read(cx).last())
            .map_or(&[][..], |p| p.models.as_slice());
        let opencode = (self.controls.opencode.as_ref())
            .and_then(|q| q.read(cx).last())
            .map_or(&[][..], |c| c.providers.as_slice());
        let starts = match stage {
            Stage::General => self.lead_started_in(tab, cx),
            _ => None,
        };
        let active_agent = id.is_none().then(|| tab.active_agent()).flatten();
        let facts = Facts {
            started: id.is_some(),
            row,
            lead_harness: id
                .and_then(|id| self.lead_for_session(id, cx))
                .map(|lead| lead.session_harness.unwrap_or(lead.harness)),
            starts_lead: starts.is_some(),
            entry: tab.model().and_then(|m| m.read(cx).entry()),
            stage,
            agent: active_agent,
        };
        let settings = self.services.app_settings(cx);
        let bootstrap = self.services.settings.read(cx).bootstrap.read(cx).last();
        let sources = Sources {
            settings: settings.as_ref(),
            claude: &claude,
            claude_answered: (self.controls.claude.as_ref()).is_some_and(|q| {
                let probe = q.read(cx);
                probe.last().is_some() || probe.error().is_some()
            }),
            codex,
            antigravity,
            opencode,
            binaries: bootstrap.map_or(&[][..], |b| b.binaries.as_slice()),
            antigravity_supported: self.services.connection.read(cx).antigravity_supported(),
            antigravity_lead_supported: self
                .services
                .connection
                .read(cx)
                .antigravity_lead_supported(),
        };
        let Some((view, lead)) = starts else {
            return f(tab.picks(), facts, sources);
        };
        let picks = controls::lead_picks(tab.picks(), &lead, &view.project_path, sources);
        f(&picks, facts, sources)
    }

    fn lead_started_in(&self, tab: &SessionTab, cx: &App) -> Option<(LeadView, LeadSettings)> {
        let workstream = tab.emptied_lead().then(|| tab.workstream())?;
        let client = self.services.connection.read(cx).client()?;
        let settings = self.services.app_settings(cx)?.agent_control.lead();
        let leads = self.leads.read(cx).last()?;
        let view = (leads.iter()).find(|l| l.workstream_id.as_deref() == Some(workstream))?;
        (settings.enabled && client.server_features().lead_clear).then(|| (view.clone(), settings))
    }

    pub(crate) fn carried_picks(&self, tab: &SessionTab, stage: Stage, cx: &App) -> Picks {
        self.with_session_facts(tab, stage, cx, controls::carried_picks)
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

    pub(super) fn reserved_width(&self, nav: &Navigation, window: &Window, cx: &App) -> f32 {
        let Some((target, _)) = Self::target_in(nav, cx) else {
            return 0.0;
        };
        let Some(c) = self.controls_for_in(&target, nav, cx) else {
            return 0.0;
        };
        let has_goal = match &target {
            Target::Chat(tab) => Self::goal_chip_in(nav, tab, cx).is_some(),
            Target::Pty => false,
        };
        let gap = 12.0;
        let mut width = 0.0;
        if let Some(usage) = c.context.filter(|_| self.props.show_context) {
            let ctx_w = match usage.percent() {
                Some(pct) => {
                    let weight = (pct >= 90).then_some(FontWeight::SEMIBOLD);
                    8.0 + super::measure_text("ctx", Type::UiSm, None, window)
                        + 6.0
                        + 34.0
                        + 6.0
                        + super::measure_text(&format!("{pct}%"), Type::UiSm, weight, window)
                }
                None => {
                    let amount = usage.figures().unwrap_or_default();
                    8.0 + super::measure_text("ctx", Type::UiSm, None, window)
                        + 6.0
                        + super::measure_text(&amount, Type::UiSm, None, window)
                }
            };
            width += ctx_w + gap + 1.0 + gap;
        }
        if c.agent.is_some() {
            width += 26.0 + gap;
        }
        if let Some(perm) = c.permission {
            let mode = if perm.planning {
                PermissionMode::Plan
            } else {
                perm.mode
            };
            let perm_w = 16.0
                + 6.0
                + 6.0
                + super::measure_text(
                    permission_short(mode),
                    Type::Meta,
                    Some(FontWeight::SEMIBOLD),
                    window,
                );
            width += perm_w + gap;
        }
        if let Some(model) = c.model.as_ref() {
            let natural =
                12.0 + super::measure_text(
                    &model_text(model).0,
                    Type::Meta,
                    Some(FontWeight::MEDIUM),
                    window,
                ) + 6.0
                    + 12.0;
            let model_w = if self.props.compact {
                natural.min(128.0)
            } else {
                natural
            };
            width += model_w + gap;
            if let Some((effort, _)) = c.effort.as_ref().filter(|_| self.props.show_effort) {
                let effort_w = 4.0
                    + 6.0
                    + 12.0
                    + 6.0
                    + super::measure_text(
                        &effort.label,
                        Type::Meta,
                        Some(FontWeight::MEDIUM),
                        window,
                    )
                    + 6.0
                    + 12.0;
                width += effort_w;
            }
        }
        if has_goal {
            width += 1.0 + gap + 24.0 + gap;
        }
        if c.restart {
            width += 1.0 + gap + 26.0 + gap;
        }
        width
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
        if let Some(sheet) = (self.controls.breakdown.as_ref()).and_then(|b| b.sheet(cx)) {
            dump["breakdown"] = sheet.dump();
        }
        dump["cursor"] = json!(self.controls.open.and_then(|m| {
            let rows = rows(m, &c, &self.controls.expanded);
            let at = cursor_at(&rows, self.controls.cursor.as_deref())?;
            rows[at].stop().map(|(id, _)| id)
        }));
        let probes = [
            ("claude", self.controls.claude.is_some()),
            ("codex", self.controls.codex.is_some()),
            ("antigravity", self.controls.antigravity.is_some()),
            ("opencode", self.controls.opencode.is_some()),
        ];
        dump["probes"] = json!(
            probes
                .iter()
                .filter_map(|(name, read)| read.then_some(*name))
                .collect::<Vec<_>>()
        );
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
                let composer = tab.read(cx).composer(cx);
                if let Some(composer) = composer.filter(|c| !c.read(cx).has_launch()) {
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
        self.want_breakdown(&target, c.context, cx);
        let t = tokens(cx);
        let context = (c.context)
            .filter(|_| self.props.show_context)
            .map(|u| self.context_meter(u, cx));
        let agent = c
            .agent
            .as_ref()
            .map(|badge| self.agent_button(badge, &target, cx));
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
                .chain(agent)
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

    fn want_breakdown(
        &mut self,
        target: &Target,
        usage: Option<ContextUse>,
        cx: &mut Context<Self>,
    ) {
        let session = match (target, usage) {
            (Target::Chat(tab), Some(ContextUse::Measured { .. }))
                if self.controls.open == Some(Menu::Context) =>
            {
                tab.read(cx).session_id().map(str::to_string)
            }
            _ => None,
        };
        let held = self.controls.breakdown.take();
        self.controls.breakdown = session.map(|session| {
            held.filter(|b| b.is_for(&session))
                .unwrap_or_else(|| Breakdown::open(session, &self.services, cx))
        });
    }

    pub(super) fn toggle_context_row(&mut self, path: String, cx: &mut Context<Self>) {
        if let Some(breakdown) = &mut self.controls.breakdown {
            breakdown.toggle(path);
            cx.notify();
        }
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

    fn agent_button(
        &self,
        badge: &controls::ChatAgentBadge,
        target: &Target,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let name = badge.name.clone();
        let key = badge.key.clone();
        let exists = badge.exists;
        let project = match target {
            Target::Chat(tab) => Some(tab.read(cx).project_path().to_string()),
            Target::Pty => None,
        };
        let tip_name = name.clone();
        tracked(
            "status:agent",
            bar_button("status:agent", false, t.panel_2)
                .opacity(1.)
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .w(zpx(26.))
                .px_0()
                .justify_center()
                .text_color(t.ink_dim)
                .tooltip(tracked_tip(tip_name))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let Some(nav) = this.nav.upgrade() else {
                        return;
                    };
                    if exists == Some(false) {
                        nav.update(cx, |n, cx| {
                            n.show_toast(
                                Toast::new(
                                    format!("The agent \"{name}\" no longer exists."),
                                    Tone::Warn,
                                ),
                                cx,
                            );
                        });
                        return;
                    }
                    let (key, name, project) = (key.clone(), name.clone(), project.clone());
                    nav.update(cx, |n, cx| {
                        n.open_workshop_agent(key, name, project, window, cx)
                    });
                }))
                .child(icon(Key::Agents, Size::Xs)),
        )
        .into_any_element()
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
        let plain = || {
            div()
                .id("status:ctx")
                .relative()
                .h(zpx(24.))
                .flex_none()
                .flex()
                .items_center()
                .px(zpx(4.))
        };
        let Some(percent) = usage.percent() else {
            let amount = usage.figures().unwrap_or_default();
            return tracked(
                "status:ctx",
                plain()
                    .gap(zpx(6.))
                    .typed(Type::UiSm)
                    .tooltip(tracked_tip(format!("Context {amount} tokens")))
                    .child(div().text_color(t.ink_4).child("ctx"))
                    .child(div().text_color(t.ink_dim).child(amount)),
            )
            .into_any_element();
        };
        let Some(figures) = usage.figures() else {
            return tracked(
                "status:ctx",
                plain()
                    .tooltip(tracked_tip(format!("Context {percent}%")))
                    .child(usage_meter("ctx", percent, t)),
            )
            .into_any_element();
        };
        let trigger = tracked(
            "status:ctx",
            bar_button("status:ctx", true, t.panel_2)
                .px(zpx(4.))
                .when(self.controls.open != Some(Menu::Context), |el| {
                    el.tooltip(tracked_tip(format!("Context {figures}")))
                })
                .child(usage_meter("ctx", percent, t)),
        );
        let pop = self.menu(Menu::Context, "status:ctx", trigger, None, cx);
        if self.controls.open != Some(Menu::Context) {
            return pop.into_any_element();
        }
        let sheet = (self.controls.breakdown.as_ref())
            .and_then(|b| b.sheet(cx))
            .or_else(|| Sheet::unread(usage));
        if let Some(sheet) = sheet {
            let controls = cx.weak_entity();
            return pop
                .content(move |_, window, cx| {
                    let below = zpx(54.).to_pixels(window.rem_size());
                    sheet.render(window.viewport_size().height - below, &controls, cx)
                })
                .into_any_element();
        }
        let Some(detail) = usage.detail() else {
            return pop.into_any_element();
        };
        let (fill, ..) = meter_colors(percent, t);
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
                                    .child(detail.tokens.clone()),
                            ),
                    )
                    .child(
                        div()
                            .mt(zpx(8.))
                            .h(zpx(6.))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(t.edge)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(detail.share))
                                    .rounded_full()
                                    .bg(fill),
                            ),
                    )
                    .child(
                        div()
                            .mt(zpx(10.))
                            .flex()
                            .flex_col()
                            .gap(zpx(4.))
                            .typed(Type::Ui)
                            .child(line("Used", detail.used.clone()))
                            .child(line("Free space", detail.free.clone())),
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
        let (text, named) = model_text(model);
        let tooltip = match named {
            true => format!("Model: {text}"),
            false => "Model".into(),
        };
        let trigger = tracked(
            "status:model",
            bar_button("status:model", c.interactive, t.panel_2)
                .when(self.props.protect_model, |el| el.flex_none())
                .when(!self.props.protect_model, |el| el.min_w_0().flex_shrink_1())
                // `compact && "max-w-32"`: below 640 the bar gives the model 128px.
                .when(self.props.compact, |el| el.max_w(zpx(128.)))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .when(self.controls.open != Some(Menu::Model), |el| {
                    el.tooltip(tip(tooltip))
                })
                .child(
                    (div().min_w_0().truncate())
                        .when(!named, |el| el.invisible())
                        .child(text),
                )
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
            .trigger_style(shrinks(self.props.protect_model))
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
        let (before, after) = (tab.read(cx).picks().clone(), plan.picks.clone());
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
            (Some(Op::Model(model)), Some(id), _) => {
                let tab = tab.downgrade();
                self.services.call(
                    move |c| async move { c.set_session_model(id, Some(model)).await },
                    move |this: &mut Self, result, cx| {
                        let _ = tab.update(cx, |t, cx| {
                            if result.is_err() && *t.picks() == after {
                                t.set_picks(before, cx);
                            }
                        });
                        this.wrote(result, cx)
                    },
                    cx,
                )
            }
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
        self.wire_launch_for(tab.downgrade(), composer, cx);
    }

    pub(crate) fn wire_launch_for(
        &self,
        weak: WeakEntity<SessionTab>,
        composer: &Entity<Composer>,
        cx: &mut Context<Self>,
    ) {
        let controls = cx.weak_entity();
        let launch: LaunchFor = Rc::new(move |stage, cx: &App| {
            let tab = weak.upgrade()?;
            let controls = controls.upgrade()?;
            let (unpicked, has_agent) = {
                let t = tab.read(cx);
                (t.picks().is_empty(), t.active_agent().is_some())
            };
            let starts_lead = match stage {
                Stage::General => controls
                    .read(cx)
                    .lead_started_in(tab.read(cx), cx)
                    .is_some(),
                _ => false,
            };
            if unpicked && !starts_lead && !has_agent {
                return None;
            }
            let launch = controls.read(cx).with_facts(&tab, stage, cx, |p, f, s| {
                let resolved = controls::resolve(p, f, s);
                ComposerLaunch {
                    normal: resolved.launch,
                    agent_overrides: resolved.agent_overrides,
                }
            });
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
            protect_model: false,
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
