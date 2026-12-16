//! A narrow window's drawers (`narrowDrawer`): below 900 CSS px the changes aside slides over the
//! page from the right, and below 640 the projects sidebar slides out from the rail. A scrim
//! behind the open one closes it.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, DragMoveEvent,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    StatefulInteractiveElement as _, Styled as _, Window, deferred, div,
};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use hyprlayer_ui::scale::{BASE_REM, zpx};
use hyprlayer_ui::splitter::{self, Axis, Extent};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};

use super::{Navigation, Route};
use crate::state::SidebarWidth;

/// `NARROW_WIDTH` and `COMPACT_WIDTH`, in CSS px.
pub(crate) const NARROW: f32 = 900.;
pub(crate) const COMPACT: f32 = 640.;
/// `DRAWER_PEEK`: how much of the page a drawer leaves showing.
const PEEK: f32 = 72.;
pub const RAIL: f32 = 60.;
/// `PROJECT_SIDEBAR_MIN`: the sidebar's width when narrow, and the project drawer's.
pub(crate) const SIDEBAR_NARROW: f32 = 180.;
const STATUS_BAR: f32 = 34.;
const SCROLLBAR: f32 = 8.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drawer {
    Project,
    Diff,
    /// The Library's nav, which `PaneFrame` overlays on its page when narrow.
    Library,
}

impl Drawer {
    pub fn name(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Diff => "diff",
            Self::Library => "library",
        }
    }
}

/// A window length in CSS px, at the current zoom.
pub fn css(window: &Window, length: Pixels) -> f32 {
    f32::from(length) / f32::from(window.rem_size()) * BASE_REM
}

/// `useViewport`'s width: the window's width in CSS px at the current zoom.
fn viewport(window: &Window) -> f32 {
    css(window, window.viewport_size().width)
}

/// `drawerWidth`: the preferred width, leaving the page's peek.
fn drawer_width(preferred: f32, available: f32) -> f32 {
    preferred.min((available - PEEK).max(0.))
}

impl Route {
    /// `projectDrawerRoutable` and `diffDrawerRoutable`: a route that leaves keeps no drawer.
    pub fn shows_drawer(&self, drawer: Drawer) -> bool {
        match drawer {
            Drawer::Project => self.project_path().is_some(),
            Drawer::Diff => self.project_path().is_some(),
            Drawer::Library => matches!(self, Self::Library),
        }
    }
}

/// How far past its narrowest a drag goes before the panel snaps shut.
const SNAP: f32 = 48.;
/// The panel's slide, open or shut.
const FOLD: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug)]
pub(crate) struct PanelFold {
    n: usize,
    pub(crate) opening: bool,
    pub(crate) width: f32,
}

/// The sidebar slot clipped to the rail plus the sliding share of the panel's width.
pub(crate) fn folding(slot: gpui::Div, fold: PanelFold) -> AnyElement {
    let PanelFold { n, opening, width } = fold;
    let ease = move |d: f32| match opening {
        true => 1.0 - (1.0 - d).powi(3),
        false => d * d,
    };
    slot.overflow_hidden()
        .with_animation(
            ("panel-fold", n),
            Animation::new(FOLD).with_easing(ease),
            move |el, d| {
                let share = if opening { d } else { 1.0 - d };
                el.w(zpx(RAIL + width * share))
            },
        )
        .into_any_element()
}

/// The projects sidebar handle's drag.
pub struct ResizeSidebar;

impl Navigation {
    /// `startSidebarResize`'s strip, centred on the docked sidebar's outer edge.
    pub(crate) fn sidebar_handle(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let nav = cx.weak_entity();
        let extent = Extent {
            size: width,
            min: SidebarWidth::MIN,
            max: SidebarWidth::MAX,
            grows: 1.,
        };
        let resize = move |next, _: &mut Window, cx: &mut App| {
            let _ = nav.update(cx, |nav, cx| {
                nav.set_sidebar_width(next, cx);
                nav.save();
            });
        };
        let handle = splitter::keyed("sidebar-resize", Axis::X, extent, resize, cx)
            .absolute()
            .top_0()
            .bottom_0()
            .right(zpx(-4.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |nav, e: &MouseDownEvent, window, _| {
                    nav.sidebar_resize_from = Some((width, css(window, e.position.x)));
                }),
            )
            .on_drag(ResizeSidebar, |_, _, _, cx| cx.new(|_| gpui::Empty));
        // Deferred, so the half over the page paints and takes the press above it.
        deferred(tracked("sidebar-resize", handle)).into_any_element()
    }

    pub(crate) fn drag_sidebar(
        &mut self,
        e: &DragMoveEvent<ResizeSidebar>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((width, from)) = self.sidebar_resize_from else {
            return;
        };
        let next = width + css(window, e.event.position.x) - from;
        // Dragged well past its narrowest, the panel snaps shut at the width it had.
        if next < SidebarWidth::MIN - SNAP {
            self.sidebar_resize_from = None;
            // It slides shut from the width the drag left it at; the width it had is kept.
            let at = self.sidebar_width();
            self.state.sidebar_width = SidebarWidth::new(width);
            return self.fold_panel_from(true, at, cx);
        }
        self.set_sidebar_width(next, cx);
    }

    /// A dragged pane's width is written once, when the drag lets go.
    pub(crate) fn end_pane_drag(&mut self) {
        let (sidebar, aside) = (
            self.sidebar_resize_from.take(),
            self.aside_resize_from.take(),
        );
        if sidebar.or(aside).is_some() {
            self.save();
        }
    }

    fn set_sidebar_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let next = SidebarWidth::new(width);
        if next != self.state.sidebar_width {
            self.state.sidebar_width = next;
            cx.notify();
        }
    }

    /// Takes the window's width for this frame; growing past a breakpoint closes what it opened.
    pub(crate) fn follow_viewport(&mut self, window: &Window) {
        let width = viewport(window);
        let (narrow, compact) = (width < NARROW, width < COMPACT);
        let kept = match self.drawer {
            Some(_) if !narrow => None,
            Some(Drawer::Project) if !compact => None,
            open => open,
        };
        self.set_drawer(kept);
        self.viewport = (width, narrow, compact);
        let sides = gpui_component::window_paddings(window);
        // The frame also draws a 1px border on each side it isn't tiled against.
        let border = |side: Pixels| if side > Pixels::ZERO { 1.0 } else { 0.0 };
        self.frame_sides =
            css(window, sides.left + sides.right) + border(sides.left) + border(sides.right);
    }

    pub fn narrow(&self) -> bool {
        self.viewport.1
    }

    pub fn compact(&self) -> bool {
        self.viewport.2
    }

    /// `toggleSidebar`: the Library's or the Workshop's nav on its page, the drawer when compact,
    /// else the docked panel. The chord and the palette come here.
    pub fn toggle_project_sidebar(&mut self, cx: &mut Context<Self>) {
        if self.route == Route::Library {
            // Narrow, the nav is a drawer over the page, not the column it folds.
            if self.narrow() {
                self.toggle_drawer(Drawer::Library);
                return cx.notify();
            }
            return self.toggle_library_nav(cx);
        }
        if let (Route::Workshop, Some(page)) = (&self.route, &self.workshop) {
            return page.update(cx, |p, cx| p.toggle_nav(cx));
        }
        // Only a project page has a panel; elsewhere the fold would be saved unseen.
        if self.route.project_path().is_none() {
            return;
        }
        if self.compact() {
            self.toggle_drawer(Drawer::Project);
        } else {
            self.fold_panel(!self.state.sidebar_collapsed, cx);
        }
        cx.notify();
    }

    /// Folds or unfolds the docked panel, sliding it unless motion is reduced.
    pub(crate) fn fold_panel(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        let shown = self.sidebar_width();
        self.fold_panel_from(collapsed, shown, cx);
    }

    /// `fold_panel`, its slide starting from `shown`, the width the panel is drawn at now.
    fn fold_panel_from(&mut self, collapsed: bool, shown: Option<f32>, cx: &mut Context<Self>) {
        if collapsed == self.state.sidebar_collapsed {
            return;
        }
        self.state.sidebar_collapsed = collapsed;
        self.save();
        let width = shown.or_else(|| self.sidebar_width());
        self.panel_fold = width.filter(|_| !cx.reduce_motion()).map(|width| {
            self.panel_folds += 1;
            PanelFold {
                n: self.panel_folds,
                opening: !collapsed,
                width,
            }
        });
        if let Some(fold) = self.panel_fold {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FOLD).await;
                let _ = this.update(cx, |this, cx| {
                    if this.panel_fold.is_some_and(|f| f.n == fold.n) {
                        this.panel_fold = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub fn toggle_drawer(&mut self, drawer: Drawer) {
        let next = (self.drawer != Some(drawer)).then_some(drawer);
        self.set_drawer(next);
    }

    /// The docked sidebar's width: `projectSidebarWidth`, none when it isn't docked.
    pub fn sidebar_width(&self) -> Option<f32> {
        let shown = !self.compact()
            && !self.state.sidebar_collapsed
            && !matches!(
                self.route,
                Route::Home | Route::Library | Route::Settings | Route::Workshop
            );
        shown.then(|| match self.narrow() {
            true => SIDEBAR_NARROW,
            false => self.state.sidebar_width.get(),
        })
    }

    /// The page's width beside the rail and the docked sidebar.
    pub fn page_width(&self) -> f32 {
        self.viewport.0 - RAIL - self.sidebar_width().unwrap_or(0.)
    }

    /// The page's drawn width: `page_width` less the client frame's shadow insets, which an untiled
    /// window's viewport includes.
    pub fn board_width(&self) -> f32 {
        self.page_width() - self.frame_sides
    }

    /// The docked aside's width: the drawer's rule, so a wide drag on a narrower page leaves the
    /// panes their peek rather than running off the window. A docked page is at least
    /// `NARROW - RAIL - SidebarWidth::MAX` wide, so this never drops below the aside's minimum.
    pub fn docked_aside_width(&self) -> f32 {
        drawer_width(self.state.aside_width.get(), self.page_width())
    }

    pub(super) fn toast_aside_width(&self) -> f32 {
        if self.route.item().is_some()
            && !crate::features::review::shown(self)
            && (crate::features::changes::shows(self) || self.drawer == Some(Drawer::Diff))
        {
            self.docked_aside_width()
        } else {
            0.0
        }
    }

    /// The scrim and the open drawer, over the body row; the scrim sits right of the sidebar.
    pub(crate) fn render_drawers(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(open) = self.drawer else {
            return Vec::new();
        };
        let t = tokens(cx);
        let left = RAIL + self.sidebar_width().unwrap_or(0.);
        let panel = match open {
            // The rail's projects panel, which is no project page's: it shows wherever the route
            // keeps it, and `toggleSidebar` on Library or Settings opens no projects drawer.
            Drawer::Project if self.route.shows_drawer(open) => {
                let props = self.sidebar_props();
                self.sidebar.update(cx, |s, cx| s.sync(props, cx));
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(zpx(RAIL))
                        .w(zpx(drawer_width(SIDEBAR_NARROW, self.viewport.0 - RAIL)))
                        .shadow_lg()
                        .occlude()
                        .child(self.sidebar_drawer.clone()),
                )
            }
            Drawer::Project => None,
            Drawer::Library => None,
            Drawer::Diff => {
                let width = drawer_width(self.state.aside_width.get(), self.page_width());
                let item = (self.route.item().map(str::to_string))
                    .filter(|_| !crate::features::review::shown(self));
                (item.and_then(|ws| crate::features::changes::panel(self, &ws, true, window, cx)))
                    .map(|panel| {
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom(zpx(STATUS_BAR))
                            .w(zpx(width))
                            .border_l_1()
                            .border_color(t.edge)
                            .bg(t.panel)
                            .shadow_lg()
                            .occlude()
                            .child(panel)
                    })
            }
        };
        let scrim = tracked(
            "drawer-scrim",
            div()
                .id("drawer-scrim")
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .left(zpx(left))
                .bg(hyprlayer_ui::theme::scrim(cx))
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_drawer(None);
                    cx.notify();
                })),
        )
        .into_any_element();
        // A drawer with nothing to show draws no scrim and does not stay open: a lone scrim
        // would swallow the page, and a drawer no one can see would eat the next Escape. The
        // Library's is the exception: its nav comes from its own page, deferred over this scrim.
        match (open, panel) {
            (Drawer::Library, _) if self.library.page.is_some() => vec![scrim],
            (_, Some(panel)) => vec![
                scrim,
                tracked_with(|| format!("drawer:{}", open.name()), panel).into_any_element(),
            ],
            _ => {
                self.set_drawer(None);
                Vec::new()
            }
        }
    }
}

impl Navigation {
    /// `<main overflow-y-auto>`: a page taller than the window scrolls, and WebKit's classic 8px
    /// scrollbar (`::-webkit-scrollbar`) takes its width from the page.
    pub(crate) fn render_outlet(
        &self,
        page: AnyElement,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let len = |v: f32| zpx(v).to_pixels(window.rem_size());
        let overflowing = self.page_scroll.max_offset().y > gpui::px(0.);
        let bar = overflowing.then(|| {
            Scrollbar::vertical(&self.page_scroll)
                .mode(ScrollbarMode::Always)
                .styles(|s| {
                    s.track(|s| s.bg(gpui::transparent_black()).width(len(SCROLLBAR)))
                        .thumb(|s| {
                            s.bg(t.panel_2)
                                .width(len(SCROLLBAR - 4.))
                                .inset(len(2.))
                                .radius(len(SCROLLBAR))
                        })
                        .thumb_hover(|s| s.bg(t.edge))
                        .thumb_active(|s| s.bg(t.edge))
                })
        });
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                div()
                    .id("page")
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&self.page_scroll)
                    .when(overflowing, |el| el.pr(zpx(SCROLLBAR)))
                    .child(page),
            )
            .children(bar)
            .into_any_element()
    }
}
