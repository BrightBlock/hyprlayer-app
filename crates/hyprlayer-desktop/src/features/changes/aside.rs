//! Workstream aside switcher: orchestrates Plan, Goal, Lead, Changes, Tasks and Scripts.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use hyprlayer_models::{LeadView, Stage, WorktreeMode};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::splitter::{self, Axis, Extent};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::{ChangesPanel, checks as pr_checks};
use crate::features::plan;
use crate::features::session::rows;
use crate::features::session::tab::SessionTab;
use crate::features::session::transcript::Transcript;
use crate::navigation::drawer::css;
use crate::navigation::{Drawer, Navigation, ShellServices};
use crate::state::{AsideView, AsideWidth};

/// The sidebar beside `workstream`'s panes, built on first sight so its worktree watch is armed
/// even while it is hidden.
pub fn aside(
    nav: &mut Navigation,
    workstream: &str,
    window: &mut Window,
    cx: &mut Context<Navigation>,
) -> Option<AnyElement> {
    let view = nav.workstream(workstream, cx)?;
    if nav
        .changes
        .as_ref()
        .is_none_or(|c| c.read(cx).workstream != workstream)
    {
        let services = cx.global::<ShellServices>().clone();
        let folder = view.item.worktree_mode == WorktreeMode::Folder;
        let (ws, workstreams, sessions) = (
            workstream.to_string(),
            nav.workstreams.clone(),
            nav.sessions.clone(),
        );
        let settings = nav.services.settings.clone();
        nav.changes = Some(cx.new(|cx| {
            ChangesPanel::new(services, ws, folder, workstreams, sessions, settings, cx)
        }));
    }
    if !shows(nav) {
        return None;
    }
    let t = tokens(cx);
    let width = nav.docked_aside_width();
    // A right-hand scripts dock sits between the panel and CI Checks.
    let docked = nav.scripts.read(cx).right_dock(workstream);
    let panel = panel(nav, workstream, !docked, window, cx)?;
    // `startDiffResize`: an 8px strip centred on the aside's outer edge, from inside its 1px border.
    let nav_entity = cx.weak_entity();
    let extent = Extent {
        size: width,
        min: AsideWidth::MIN,
        max: AsideWidth::MAX,
        grows: -1.,
    };
    let widen = move |next, _: &mut Window, cx: &mut App| {
        let _ = nav_entity.update(cx, |nav, cx| {
            nav.state.aside_width = AsideWidth::new(next);
            nav.save();
            cx.notify();
        });
    };
    let handle = splitter::keyed("changes-resize", Axis::X, extent, widen, cx)
        .absolute()
        .top_0()
        .bottom_0()
        .left(zpx(-5.))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |nav, e: &MouseDownEvent, window, _| {
                nav.aside_resize_from = Some((width, css(window, e.position.x)));
            }),
        )
        .on_drag(Resize, |_, _, _, cx| cx.new(|_| gpui::Empty));
    Some(
        tracked(
            "changes",
            div()
                .relative()
                .w(zpx(width))
                .flex_none()
                .h_full()
                .border_l_1()
                .border_color(t.edge)
                .bg(t.panel)
                .child(panel)
                .child(tracked("changes-resize", handle)),
        )
        .into_any_element(),
    )
}

/// `PrChecksPanel`, last in the aside's column; under a right dock it draws the aside's left edge.
pub fn checks(nav: &Navigation, docked: bool, cx: &mut App) -> Option<Entity<pr_checks::Checks>> {
    let checks = (nav.changes.as_ref()).map(|c| c.read(cx).checks.clone())?;
    checks.update(cx, |c, _| c.docked = docked);
    Some(checks)
}

/// The switcher row over the panel it picks: what the aside shows, and the narrow Diff drawer.
pub fn panel(
    nav: &mut Navigation,
    workstream: &str,
    with_checks: bool,
    window: &mut Window,
    cx: &mut Context<Navigation>,
) -> Option<gpui::Div> {
    let switcher = switcher(nav, cx);
    let picked = match aside_view(nav, cx) {
        AsideView::Plan => plan_panel(nav, workstream, window, cx)?,
        AsideView::Goal => nav.goal.as_ref()?.aside.clone().into_any_element(),
        AsideView::Changes => column(nav, cx)?.into_any_element(),
    };
    let checks = with_checks.then(|| checks(nav, false, cx)).flatten();
    Some(
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(switcher)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(picked),
            )
            .children(checks),
    )
}

pub fn column(nav: &mut Navigation, cx: &mut Context<Navigation>) -> Option<gpui::Div> {
    let changes = nav.changes.clone()?;
    let lead = lead_tab(nav, cx).is_some();
    let tasks = (!lead)
        .then(|| {
            nav.active_view()
                .and_then(|v| crate::features::session::tab::SessionTab::of(&v))
                .and_then(|tab| tab.read(cx).model().cloned())
                .and_then(|s| crate::features::session::tasks::tasks_panel(&s, cx))
        })
        .flatten();
    let panel = match lead {
        true => nav.lead_panel.clone().into_any_element(),
        false => changes.into_any_element(),
    };
    Some(
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(panel),
            )
            .children(tasks),
    )
}

pub fn is_lead_tab(nav: &Navigation, cx: &App) -> bool {
    lead_tab(nav, cx).is_some()
}

/// `leadTab`: the focused tab holds the project's Lead session, so the aside is the Lead's.
fn lead_tab(nav: &Navigation, cx: &App) -> Option<(String, LeadView)> {
    let project = nav.route.project_path()?.to_string();
    let lead = nav.lead_for(&project, cx)?;
    let session = lead.session_id.as_deref()?;
    let matched = match nav.active_view() {
        Some(view) => SessionTab::of(&view)?.read(cx).session_id() == Some(session),
        None => nav
            .route
            .item()
            .and_then(|ws| nav.state.tabs.get(ws)?.active_tab())
            .is_some_and(|tab| {
                tab.spec.kind == crate::tabs::tree::SESSION
                    && tab.spec.key.as_deref() == Some(session)
            }),
    };
    matched.then_some((project, lead))
}

/// The project whose Lead panel is currently shown in the workstream aside or narrow Diff drawer.
pub fn aside_lead_project(nav: &Navigation, cx: &App) -> Option<String> {
    nav.route.item()?;
    if !(shows(nav) || nav.drawer == Some(Drawer::Diff)) {
        return None;
    }
    if aside_view(nav, cx) != AsideView::Changes {
        return None;
    }
    lead_tab(nav, cx).map(|(project, _)| project)
}

/// What a built Plan panel is for. An inline plan's key names no file, so the session whose
/// transcript holds it is part of the panel's identity.
#[derive(PartialEq, Eq)]
pub struct PlanAsideKey {
    workstream: String,
    key: String,
    session: Option<String>,
}

/// What `usePlanAside` watches on `asideSessionId`, the focused tab's session: its own plan file,
/// its stage, whether it runs, and `hydrated` — a whole log read, so a missing plan means none.
struct PlanSignal {
    session: String,
    plan: Option<String>,
    stage: Stage,
    live: bool,
    hydrated: bool,
}

fn plan_signal(nav: &Navigation, cx: &App) -> Option<PlanSignal> {
    let view = nav.active_view()?;
    let model = SessionTab::of(&view)?.read(cx).model().cloned()?;
    let model = model.read(cx);
    let entry = model.entry()?;
    Some(PlanSignal {
        session: entry.id.clone(),
        // `usePlanKey`: the inline key too, which the panel reads from the transcript.
        plan: rows::session_plan(&entry.view.items, entry.stage).map(|plan| plan.key),
        stage: entry.stage,
        live: entry.live,
        hydrated: !entry.view.items.is_empty() && !entry.reloading,
    })
}

fn plan_path(nav: &Navigation, cx: &App) -> Option<String> {
    plan_signal(nav, cx)?.plan
}

/// `usePlanAside`: the aside opens on the focused session's plan, once per session per run.
/// The implement stage's plan opens whatever the aside shows; a plan the session writes while it
/// runs opens only over a Plan panel, a hidden aside, or a Changes the person never picked.
pub fn follow_plan(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    let Some(signal) = plan_signal(nav, cx) else {
        return;
    };
    if signal.stage == Stage::Implement {
        if signal.plan.is_some() && nav.plan_auto_opened.insert(signal.session) {
            open_plan(nav, cx);
        }
        return;
    }
    if signal.plan.is_none() {
        // A restoring session is empty until its whole log lands, plan included; not a creation.
        if signal.hydrated {
            nav.plan_seen_without.insert(signal.session);
        }
        return;
    }
    if !signal.live || !nav.plan_seen_without.contains(&signal.session) {
        return;
    }
    if !nav.plan_auto_opened.insert(signal.session) {
        return;
    }
    let hidden = match nav.narrow() {
        true => nav.drawer != Some(Drawer::Diff),
        false => nav.state.changes_hidden,
    };
    let idle = nav.state.aside_view == AsideView::Changes && !nav.aside_view_chosen;
    if shows_plan(nav) || hidden || idle {
        open_plan(nav, cx);
    }
}

/// `asideShowsPlan`: the Plan panel is the one on screen.
fn shows_plan(nav: &Navigation) -> bool {
    nav.state.aside_view == AsideView::Plan
        && match nav.narrow() {
            true => nav.drawer == Some(Drawer::Diff),
            false => !nav.state.changes_hidden,
        }
}

/// `openPlanPreview`'s reveal: the Plan panel, and the aside or drawer that holds it.
fn open_plan(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    nav.state.aside_view = AsideView::Plan;
    match nav.narrow() {
        true => nav.set_drawer(Some(Drawer::Diff)),
        false => nav.state.changes_hidden = false,
    }
    nav.save();
    cx.notify();
}

/// The aside's Plan segment shows: the focused session has a plan file.
pub fn plan_available(nav: &Navigation, cx: &App) -> bool {
    plan_path(nav, cx).is_some()
}

/// The aside's Goal segment shows: the focused session has a goal, live or ended.
fn goal_available(nav: &Navigation, cx: &App) -> bool {
    (nav.goal.as_ref()).is_some_and(|w| w.source.read(cx).goal(cx).is_some())
}

/// `resolveAsideView`: the picked view while it is available, else Plan, else Goal, else Changes.
pub fn aside_view(nav: &Navigation, cx: &App) -> AsideView {
    let (plan, goal) = (plan_available(nav, cx), goal_available(nav, cx));
    match nav.state.aside_view {
        AsideView::Changes => AsideView::Changes,
        AsideView::Plan if plan => AsideView::Plan,
        AsideView::Goal if goal => AsideView::Goal,
        _ if plan => AsideView::Plan,
        _ if goal => AsideView::Goal,
        _ => AsideView::Changes,
    }
}

/// The aside's slice of the drive bridge's `state`.
pub fn dump(nav: &Navigation, cx: &App) -> Value {
    let view = aside_view(nav, cx);
    json!({
        "hidden": nav.state.changes_hidden,
        "width": nav.state.aside_width.get(),
        "view": view.as_str(),
        "segments": segments(nav, cx).iter().map(|v| v.as_str()).collect::<Vec<_>>(),
        "changesLabel": changes_label(nav, cx),
        "plan": (nav.plan_aside.as_ref())
            .filter(|_| view == AsideView::Plan)
            .map(|(_, panel)| panel.read(cx).dump(cx)),
        "goal": (view == AsideView::Goal)
            .then(|| nav.goal.as_ref().map(|w| w.aside.read(cx).dump(cx)))
            .flatten(),
    })
}

/// The third segment reads Lead on the Lead's own tab, where it shows the Lead's panel.
fn changes_label(nav: &Navigation, cx: &App) -> &'static str {
    match lead_tab(nav, cx) {
        Some(_) => "Lead",
        None => "Changes",
    }
}

/// The segments the switcher offers: none until Plan or Goal has something to show.
pub fn segments(nav: &Navigation, cx: &App) -> Vec<AsideView> {
    let (plan, goal) = (plan_available(nav, cx), goal_available(nav, cx));
    match plan || goal {
        true => [
            plan.then_some(AsideView::Plan),
            goal.then_some(AsideView::Goal),
            Some(AsideView::Changes),
        ]
        .into_iter()
        .flatten()
        .collect(),
        false => Vec::new(),
    }
}

/// `SegmentedControl` over the aside's panels, shown only once one of Plan and Goal has
/// something to show. A lone Changes segment is no switcher, so it stays hidden.
fn switcher(nav: &Navigation, cx: &mut Context<Navigation>) -> Option<AnyElement> {
    let views = segments(nav, cx);
    if views.is_empty() {
        return None;
    }
    let (t, shown) = (tokens(cx), aside_view(nav, cx));
    let changes = changes_label(nav, cx);
    let segment = |this: AsideView, cx: &mut Context<Navigation>| {
        let (id, on) = (format!("aside-view:{}", this.as_str()), shown == this);
        let label = match this {
            AsideView::Plan => "Plan",
            AsideView::Goal => "Goal",
            AsideView::Changes => changes,
        };
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .px(zpx(10.))
                .py(zpx(2.))
                .rounded(zpx(2.))
                .cursor_pointer()
                .typed(Type::Ui)
                .font_weight(if on {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if on { t.ink } else { t.ink_2 })
                .when(on, |el| el.bg(t.panel).shadow_sm())
                .hover(move |s| s.text_color(t.ink))
                // `setAsideView` records the choice, which auto-open never overrides.
                .on_click(cx.listener(move |nav, _, _, cx| {
                    nav.state.aside_view = this;
                    nav.aside_view_chosen = true;
                    nav.save();
                    cx.notify();
                }))
                .child(label),
        )
    };
    let buttons: Vec<_> = views.into_iter().map(|v| segment(v, cx)).collect();
    Some(
        div()
            .flex()
            .flex_none()
            .h(zpx(36.))
            .items_center()
            .px(zpx(8.))
            .border_b_1()
            .border_color(t.edge)
            .child(
                div()
                    .flex()
                    .items_center()
                    .rounded(zpx(3.))
                    .bg(t.panel_2)
                    .p(zpx(2.))
                    .children(buttons),
            )
            .into_any_element(),
    )
}

/// The focused session's transcript, which holds an inline plan's text and the card to jump to.
fn focused_transcript(nav: &Navigation, cx: &App) -> Option<Entity<Transcript>> {
    let view = nav.active_view()?;
    SessionTab::of(&view)?.read(cx).transcript(cx)
}

/// The Plan panel, built once per plan and kept while it stays the focused session's.
fn plan_panel(
    nav: &mut Navigation,
    workstream: &str,
    window: &mut Window,
    cx: &mut Context<Navigation>,
) -> Option<AnyElement> {
    let signal = plan_signal(nav, cx)?;
    let path = signal.plan?;
    let inline = (path == rows::INLINE_PLAN_KEY)
        .then(|| focused_transcript(nav, cx))
        .flatten();
    let at = PlanAsideKey {
        workstream: workstream.to_string(),
        key: path.clone(),
        session: inline.is_some().then_some(signal.session),
    };
    let project = nav.workstream(workstream, cx)?.item.project_path;
    if (nav.plan_aside.as_ref()).is_none_or(|(keyed, _)| *keyed != at) {
        let services = nav.services();
        let view = plan::aside(services, workstream, &project, &path, inline, window, cx);
        nav.plan_aside = Some((at, view));
    }
    (nav.plan_aside.as_ref()).map(|(_, view)| view.clone().into_any_element())
}

/// The resize handle's drag.
pub struct Resize;

pub fn shows(nav: &Navigation) -> bool {
    !nav.state.changes_hidden && !nav.narrow()
}

/// `startEdgeDrag`: the delta from where the drag started, since the pointer sits anywhere in the
/// 8px handle and GPUI starts a drag only once it has moved.
pub fn resize(
    nav: &mut Navigation,
    event: &gpui::DragMoveEvent<Resize>,
    window: &mut Window,
    cx: &mut Context<Navigation>,
) {
    let Some((width, from)) = nav.aside_resize_from else {
        return;
    };
    // The aside's right edge is the window's, so dragging left widens it.
    let next = AsideWidth::new(width + from - css(window, event.event.position.x));
    if next != nav.state.aside_width {
        nav.state.aside_width = next;
        cx.notify();
    }
}

/// `view.toggleChangesSidebar`, on a workstream page.
pub fn toggle(nav: &mut Navigation, window: &mut Window, cx: &mut Context<Navigation>) {
    let Some(ws) = nav.route.item().map(str::to_string) else {
        return;
    };
    if nav.narrow() {
        nav.toggle_drawer(crate::navigation::Drawer::Diff);
    } else {
        nav.state.changes_hidden = !nav.state.changes_hidden;
        if nav.state.changes_hidden {
            nav.scripts
                .update(cx, |s, cx| s.release_focus(&ws, window, cx));
        }
        nav.save();
    }
    cx.notify();
}

/// The shown workstream's panel.
pub(super) fn shown(nav: &Navigation, cx: &App) -> Option<Entity<ChangesPanel>> {
    let ws = nav.route.item()?;
    nav.changes.clone().filter(|p| p.read(cx).workstream == ws)
}
