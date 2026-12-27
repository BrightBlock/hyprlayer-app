//! `CoachMark`, `WhatsNewCard`, `ReleaseNotesCard` and `TourResumeButton`, drawn over the shell.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Bounds, Context, Div, ElementId, Entity, Focusable as _, FontWeight,
    HighlightStyle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels,
    Render, SharedString, Size, Stateful, StatefulInteractiveElement as _, Styled as _, StyledText,
    Window, canvas, div, relative, svg,
};
use hyprlayer_ui::art;
use hyprlayer_ui::elevation;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::{BASE_REM, zpx};
use hyprlayer_ui::theme::{Ground, Tokens, scrim, tokens};
use hyprlayer_ui::track::{Anchors, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::place::{MARGIN, Placement, grow, is_visible, place_coach};
use super::release_notes::SHOWN_NOTES;
use super::steps::{self, Need, Side, Step, TourPath, TryIt};
use super::{Frame, Search, Tour, Unmet, step_body};
use crate::navigation::AddProjectMode as AddMode;
use crate::navigation::SettingsSection as Section;

const WIDTH: f32 = 344.0;
const INTRO_WIDTH: f32 = 480.0;
const CARD_WIDTH: f32 = 392.0;
/// `STATUS_BAR_HEIGHT`: the card sits 12px above the bar.
const STATUS_BAR: f32 = 28.0;
const RESUME_HEIGHT: f32 = 24.0;
/// `ui.tsx`'s Popover `GAP`.
const RESUME_GAP: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fix {
    OpenProject,
    Binaries,
    Lead,
    ShowPanel,
    SendJob,
    TryAgain,
    TakeMeThere,
}

impl Fix {
    fn label(self) -> &'static str {
        match self {
            Self::OpenProject => "Open a project…",
            Self::Binaries => "Open Settings → Tools",
            Self::Lead => "Open Settings → Lead Engineer",
            Self::ShowPanel => "Show the Lead panel",
            Self::SendJob => "Go back and send it",
            Self::TryAgain => "Try again",
            Self::TakeMeThere => "Take me there",
        }
    }

    fn for_need(need: Need) -> Self {
        match need {
            Need::Project => Self::OpenProject,
            Need::Engine => Self::Binaries,
            Need::Lead => Self::Lead,
            Need::LeadPanel => Self::ShowPanel,
            Need::LeadStarted | Need::Task => Self::SendJob,
            Need::Server => Self::TryAgain,
        }
    }
}

/// What the coach mark drew last frame, for the dump.
pub(super) struct Shown {
    notice: Option<String>,
    fix: Option<Fix>,
    anchored: Option<Bounds<Pixels>>,
    also: Option<Bounds<Pixels>>,
    placement: Option<Placement>,
    intro: bool,
    can_advance: bool,
}

pub(super) fn row_icon(id: &str) -> Key {
    match id {
        "wn.remote" => Key::LeadRemote,
        "wn.resume" => Key::History,
        "wn.server" => Key::Server,
        _ => Key::Info,
    }
}

/// A replay is the feature tours, opened on purpose, so it names no release: the release's own
/// notes carry that. The version keeps its own case: an uppercased `-rc.3` reads as a different tag.
pub(super) fn card_label(c: &super::selection::CardContent) -> String {
    match c.replay {
        true => "FEATURE TOURS".to_string(),
        false => format!("NEW SINCE {}", c.since),
    }
}

pub(super) fn release_label(e: &hyprlayer_models::ReleaseNotes) -> String {
    format!("WHAT’S NEW IN {}", e.version)
}

fn label(path: TourPath, index: usize, total: usize) -> String {
    format!("{} · {} of {total}", path.label(), index + 1).to_uppercase()
}

/// `Button size="sm"`: ghost or primary, 24px.
fn sm_button(
    id: impl Into<ElementId>,
    primary: bool,
    enabled: bool,
    ground: Ground,
    t: Tokens,
) -> Stateful<Div> {
    let el = div()
        .id(id)
        .relative()
        .h(zpx(24.0))
        .px(zpx(8.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(6.0))
        .rounded(zpx(3.0))
        .border_1()
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM);
    let (bg, hover) = if primary {
        (t.accent, t.accent_hover)
    } else {
        (t.fill(ground), t.edge.opacity(0.6))
    };
    let el = el
        .border_color(if primary { t.accent } else { t.edge })
        .bg(bg)
        .text_color(if primary { t.accent_ink } else { t.ink });
    if enabled {
        el.cursor_pointer().hover(move |s| s.bg(hover))
    } else {
        el.opacity(0.5)
    }
}

/// The footer's quiet text buttons: Skip tour, Back, Later.
fn text_button(id: impl Into<ElementId>, height: f32, t: Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h(zpx(height))
        .px(zpx(8.0))
        .flex()
        .flex_none()
        .items_center()
        .rounded(zpx(3.0))
        .typed(Type::Ui)
        .text_color(t.ink_dim)
        .cursor_pointer()
        .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
}

fn close_button(id: &'static str, t: Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .size(zpx(24.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(zpx(3.0))
        .text_color(t.ink_dim)
        .cursor_pointer()
        .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
        .child(icon(Key::Close, IconSize::Xs))
}

/// The corner the What's new and release cards sit in: above the status bar, and no taller than
/// the window, so a zoomed or short window scrolls the card's body instead of losing its top.
fn card_slot(card: impl IntoElement) -> AnyElement {
    div()
        .absolute()
        .top(zpx(8.0))
        .right(zpx(16.0))
        .bottom(zpx(STATUS_BAR + 12.0))
        .w(zpx(CARD_WIDTH))
        .flex()
        .flex_col()
        .justify_end()
        .child(card)
        .into_any_element()
}

fn card_body(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .flex_shrink_1()
        .min_h_0()
        .overflow_y_scroll()
}

fn card_frame(t: Tokens, cx: &App) -> Div {
    div()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .shadow(elevation::tour(cx))
}

/// The edge facing the anchor gets the caret: a 9px square turned 45°.
fn caret(side: Side, offset: f32, t: Tokens) -> Div {
    let at = zpx(offset - 2.0);
    let el = caret_glyph(side, t);
    match side {
        Side::Top => el.bottom(zpx(-7.0)).left(at),
        Side::Bottom => el.top(zpx(-7.0)).left(at),
        Side::Left => el.right(zpx(-7.0)).top(at),
        Side::Right => el.left(zpx(-7.0)).top(at),
    }
}

/// A window-pixel rect in CSS px at `zoom`.
fn css_bounds(b: Bounds<Pixels>, zoom: f32) -> Bounds<Pixels> {
    Bounds::new(
        gpui::point(b.origin.x / zoom, b.origin.y / zoom),
        css_size(b.size, zoom),
    )
}

fn css_size(s: Size<Pixels>, zoom: f32) -> Size<Pixels> {
    gpui::size(s.width / zoom, s.height / zoom)
}

/// The caret's 13px box, unplaced.
fn caret_glyph(side: Side, t: Tokens) -> Div {
    let edge = match side {
        Side::Top => art::CARET_TOP,
        Side::Bottom => art::CARET_BOTTOM,
        Side::Left => art::CARET_LEFT,
        Side::Right => art::CARET_RIGHT,
    };
    div()
        .absolute()
        .size(zpx(13.0))
        .child(
            svg()
                .absolute()
                .inset_0()
                .path(art::CARET_FILL)
                .text_color(t.panel),
        )
        .child(svg().absolute().inset_0().path(edge).text_color(t.edge))
}

fn paragraph(text: String, chords: Vec<std::ops::Range<usize>>, t: Tokens) -> StyledText {
    let chip = HighlightStyle {
        color: Some(t.ink_dim),
        background_color: Some(t.panel.opacity(0.7)),
        font_weight: Some(FontWeight::MEDIUM),
        ..Default::default()
    };
    StyledText::new(text)
        .with_highlights(chords.iter().map(|r| (r.clone(), chip)))
        .with_font_family_overrides(chords.into_iter().map(|r| (r, fonts::MONO.into())))
}

fn points(step: &Step, t: Tokens) -> Option<Div> {
    let rows = step.points.iter().enumerate().map(|(i, p)| {
        div()
            .flex()
            .gap(zpx(10.0))
            .px(zpx(14.0))
            .py(zpx(10.0))
            .when(i > 0, |el| el.border_t_1().border_color(t.edge_2))
            .child(
                div()
                    .size(zpx(22.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(t.edge)
                    .typed(Type::Meta)
                    .text_color(t.ink)
                    .child((i + 1).to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(p.title),
                    )
                    .child(div().typed(Type::Body).text_color(t.ink_2).child(p.text)),
            )
    });
    (!step.points.is_empty()).then(|| {
        div()
            .mt(zpx(4.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.surface)
            .flex()
            .flex_col()
            .children(rows)
    })
}

impl Tour {
    fn fix(&mut self, fix: Fix, window: &mut Window, cx: &mut Context<Self>) {
        match fix {
            Fix::OpenProject => self
                .nav
                .update(cx, |n, cx| n.add_project(AddMode::Disk, None, window, cx)),
            Fix::Binaries => self
                .nav
                .update(cx, |n, cx| n.open_settings(Section::Binaries, None, cx)),
            Fix::Lead => self
                .nav
                .update(cx, |n, cx| n.open_settings(Section::Lead, None, cx)),
            Fix::ShowPanel => self.nav.update(cx, |n, cx| {
                n.state.lead_panel_hidden = false;
                n.save();
                cx.notify();
            }),
            Fix::SendJob => self.update_store(cx, |s| s.go_to(steps::SEND_STEP)),
            Fix::TryAgain | Fix::TakeMeThere => self.retry(cx),
        }
    }

    fn render_try_it(
        &self,
        try_it: &TryIt,
        done: bool,
        project: Option<String>,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let use_prompt = try_it
            .prompt
            .zip(project)
            .filter(|_| !done)
            .map(|(prompt, project)| {
                div().flex().px(zpx(12.0)).pt(zpx(10.0)).child(tracked(
                    "tour-use-prompt",
                    sm_button("tour-use-prompt", false, true, Ground::Surface, t)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let project = project.clone();
                            this.nav.update(cx, |n, cx| {
                                n.offer_lead_draft(&project, prompt, window, cx)
                            });
                        }))
                        .child(try_it.prompt_label.unwrap_or("Use this")),
                ))
            });
        let status = if done {
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .px(zpx(12.0))
                .py(zpx(10.0))
                .child(div().text_color(t.ok).child(icon(Key::Check, IconSize::Xs)))
                .child(
                    div()
                        .min_w_0()
                        .typed(Type::Meta)
                        .text_color(t.ink_2)
                        .child(try_it.done),
                )
        } else {
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .px(zpx(12.0))
                .py(zpx(10.0))
                .child(
                    div()
                        .size(zpx(11.0))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(t.ink_4),
                )
                // GPUI text's min-content is its unwrapped width, so without `min_w_0` nothing shrinks.
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(try_it.waiting),
                )
                .child(tracked(
                    "tour-try-skip",
                    div()
                        .id("tour-try-skip")
                        .relative()
                        .flex_none()
                        .whitespace_nowrap()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .underline()
                        .cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(cx.listener(|this, _, _, cx| this.update_store(cx, |s| s.next())))
                        .child("Skip this step"),
                ))
        };
        div()
            .mt(zpx(12.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.surface)
            .flex()
            .flex_col()
            .child(
                div().px(zpx(12.0)).pt(zpx(10.0)).flex().child(
                    div()
                        .h(zpx(16.0))
                        .px(zpx(6.0))
                        .flex()
                        .items_center()
                        .rounded(zpx(3.0))
                        .border_1()
                        .border_color(t.edge)
                        .typed(Type::Tag)
                        .text_color(t.ink)
                        .child("TRY IT"),
                ),
            )
            .children(try_it.prompt.map(|p| {
                div()
                    .px(zpx(12.0))
                    .pt(zpx(8.0))
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child(p)
            }))
            .children(use_prompt)
            .child(status)
    }

    /// The active step's coach mark, its highlight and scrim, and the probes that measure them.
    fn render_step(
        &mut self,
        frame: Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let t = tokens(cx);
        let Frame {
            tour,
            project,
            unmet,
            target,
            also_target,
            done,
            finished,
        } = frame;
        let step = tour.step;
        let run = self.run.as_ref().expect("frame sets the run");
        let key = run.key;
        let intro = step.anchor.is_none();
        let (search, also_rect, panel) = (run.anchor, run.also, run.panel);
        let anchored = match search {
            Search::Found(b) => Some(b),
            _ => None,
        };
        let blocked = unmet.is_some() || finished;
        let missing = !blocked && !intro && search == Search::Missing && !step.anchor_optional;
        let notice = match &unmet {
            _ if finished => Some(
                "The agent has already finished, and the Lead archived its workstream, so its tab is closed."
                    .into(),
            ),
            Some(Unmet {
                need: Need::LeadPanel,
                notice: base,
            }) => {
                let shortcut =
                    crate::keymap::chord_text("view.toggleLeadPanel", cfg!(target_os = "macos"));
                Some(if shortcut.is_empty() {
                    base.to_string()
                } else {
                    format!("{base} Press {shortcut} to show it.")
                })
            }
            Some(u) => Some(u.notice.to_string()),
            None => missing.then(|| "What this step points at isn’t on screen.".into()),
        };
        let fix = unmet
            .as_ref()
            .map(|u| Fix::for_need(u.need))
            .or(missing.then_some(Fix::TakeMeThere));
        let can_advance = step.try_it.is_none() || done;
        // The layer, not the window: on Linux the window's bounds take in the frame's shadow.
        let viewport = run.layer.unwrap_or_else(|| window.viewport_size());
        let width = if intro { INTRO_WIDTH } else { WIDTH };
        // Placed in CSS px, as the coach and its caret are drawn.
        let zoom = f32::from(window.rem_size()) / BASE_REM;
        let placement = anchored.zip(panel).map(|(rect, panel)| {
            place_coach(
                css_bounds(rect, zoom),
                css_size(panel, zoom),
                step.side,
                css_size(viewport, zoom),
            )
        });
        self.shown = Some(Shown {
            notice: notice.clone(),
            fix,
            anchored,
            also: anchored.and(also_rect).filter(|_| step.also.is_some()),
            placement,
            intro,
            can_advance,
        });
        let probe = {
            let tour = cx.entity().downgrade();
            canvas(
                move |bounds, _, cx| {
                    let find = |id: &Option<String>| {
                        id.as_deref()
                            .and_then(|id| Anchors::find(cx, id))
                            .map(|b| Bounds::new(b.origin - bounds.origin, b.size))
                            .filter(|b| is_visible(*b, bounds.size))
                    };
                    let (anchor, also) = (find(&target), find(&also_target));
                    let layer = bounds.size;
                    cx.defer(move |cx| {
                        let _ =
                            tour.update(cx, |t, cx| t.observe_anchor(key, anchor, also, layer, cx));
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        if search == Search::Searching && !blocked && !intro {
            return Some(div().absolute().inset_0().child(probe).into_any_element());
        }

        let view = css_size(viewport, zoom);
        let (view_w, view_h) = (f32::from(view.width), f32::from(view.height));
        // A zoomed or short window can be shorter than the coach: its body scrolls instead.
        let max_height =
            match (anchored, placement) {
                (Some(anchor), Some(p)) => (view_h - 2.0 * MARGIN).min(
                    super::place::max_height_for(css_bounds(anchor, zoom), p.side, view),
                ),
                _ => view_h - 2.0 * MARGIN,
            }
            .max(0.0);
        let (left, top) = match (anchored, placement) {
            (Some(_), Some(p)) => (p.left, p.top),
            (Some(_), None) => (-10000.0, 0.0),
            (None, _) => {
                let height = panel.map_or(0.0, |p| f32::from(css_size(p, zoom).height));
                (
                    ((view_w - width) / 2.0).max(MARGIN),
                    (view_h * if intro { 0.14 } else { 0.3 })
                        .round()
                        .min(view_h - height - MARGIN)
                        .max(MARGIN),
                )
            }
        };
        let panel_probe = {
            let tour = cx.entity().downgrade();
            canvas(
                move |bounds, _, cx| {
                    let size = bounds.size;
                    cx.defer(move |cx| {
                        let _ = tour.update(cx, |t, cx| t.observe_panel(key, size, cx));
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        let last = tour.index + 1 == tour.steps.len();
        let next_label = match (last, tour.path) {
            (true, TourPath::FirstRun) => "Finish",
            (true, TourPath::WhatsNew) => "Done",
            (false, _) => "Next",
        };
        let total = tour.steps.len();
        let segments = (0..total).map(|i| {
            div()
                .h(zpx(3.0))
                .w(zpx(if total > 6 { 11.0 } else { 18.0 }))
                .rounded(zpx(1.0))
                .bg(match i.cmp(&tour.index) {
                    std::cmp::Ordering::Less => t.ok,
                    std::cmp::Ordering::Equal => t.accent,
                    std::cmp::Ordering::Greater => t.edge,
                })
        });
        let header = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .pt(zpx(12.0))
            .pr(zpx(8.0))
            .pl(zpx(16.0))
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .whitespace_nowrap()
                    .child(label(tour.path, tour.index, total)),
            )
            .child(div().flex().gap(zpx(3.0)).children(segments))
            .child(div().flex_1())
            .child(tracked(
                "tour-pause",
                close_button("tour-pause", t)
                    .on_click(cx.listener(|this, _, _, cx| this.pause(cx))),
            ));
        let body = div()
            .mt(zpx(6.0))
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .text_color(t.ink_2)
            .typed(if intro { Type::BodyLg } else { Type::Body })
            .children(
                step_body(step)
                    .into_iter()
                    .map(|(text, chords)| div().child(paragraph(text, chords, t))),
            )
            .children(points(step, t))
            .children(
                step.note
                    .map(|n| div().typed(Type::Meta).text_color(t.ink_dim).child(n)),
            );
        let fix_row = fix.map(|fix| {
            div()
                .mt(zpx(12.0))
                .flex()
                .flex_wrap()
                .gap(zpx(6.0))
                .child(tracked(
                    "tour-fix",
                    sm_button("tour-fix", false, true, Ground::Panel, t)
                        .on_click(cx.listener(move |this, _, window, cx| this.fix(fix, window, cx)))
                        .child(fix.label()),
                ))
        });
        let content = div()
            .id("tour-coach-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .when(intro, |el| el.px(zpx(20.0)).pt(zpx(12.0)))
            .when(!intro, |el| el.px(zpx(16.0)).pt(zpx(8.0)))
            .child(
                div()
                    .typed(if intro { Type::H3 } else { Type::Title })
                    .text_color(t.ink)
                    .child(step.title),
            )
            .child(body)
            .children(notice.clone().map(|n| {
                div()
                    .mt(zpx(12.0))
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.surface)
                    .px(zpx(12.0))
                    .py(zpx(10.0))
                    .typed(Type::Meta)
                    .text_color(t.ink_2)
                    .child(n)
            }))
            .children(fix_row)
            .children(
                step.try_it
                    .as_ref()
                    .map(|ti| self.render_try_it(ti, done, project.clone(), t, cx)),
            );
        let path = tour.path;
        let footer = div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .pt(zpx(14.0))
            .pr(zpx(12.0))
            .pb(zpx(12.0))
            .pl(zpx(8.0))
            .child(tracked(
                "tour-skip-tour",
                text_button("tour-skip-tour", 28.0, t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_store(cx, |s| s.end(Some(path)))
                    }))
                    .child("Skip tour"),
            ))
            .child(div().flex_1())
            .when(tour.index > 0, |el| {
                el.child(tracked(
                    "tour-back",
                    text_button("tour-back", 28.0, t)
                        .on_click(cx.listener(|this, _, _, cx| this.update_store(cx, |s| s.prev())))
                        .child("Back"),
                ))
            })
            .when(!can_advance && step.try_it.is_none(), |el| {
                el.child(tracked(
                    "tour-skip-step",
                    sm_button("tour-skip-step", false, true, Ground::Panel, t)
                        .on_click(cx.listener(|this, _, _, cx| this.update_store(cx, |s| s.next())))
                        .child("Skip this step"),
                ))
            })
            .child(tracked(
                "tour-next",
                sm_button("tour-next", true, can_advance, Ground::Panel, t)
                    .when(can_advance, |el| {
                        el.on_click(
                            cx.listener(|this, _, _, cx| this.update_store(cx, |s| s.next())),
                        )
                    })
                    .child(next_label),
            ));
        let coach = tracked(
            "tour-coach",
            card_frame(t, cx)
                .id("tour-coach")
                .occlude()
                .absolute()
                .left(zpx(left))
                .top(zpx(top))
                .w(zpx(width))
                .max_h(zpx(max_height))
                .flex()
                .flex_col()
                .child(panel_probe)
                .children(
                    anchored
                        .zip(placement)
                        .map(|(_, p)| caret(p.side, p.caret, t)),
                )
                .child(header)
                .child(content)
                .child(footer),
        );
        let highlight = anchored.map(|rect| {
            let hole = grow(rect, 2.0);
            let (w, h) = (viewport.width, viewport.height);
            let (x0, y0) = (hole.origin.x, hole.origin.y);
            let (x1, y1) = (x0 + hole.size.width, y0 + hole.size.height);
            let dim = scrim(cx);
            let shade = |l: Pixels, tp: Pixels, wd: Pixels, ht: Pixels| {
                div()
                    .absolute()
                    .left(l)
                    .top(tp)
                    .w(wd.max(gpui::px(0.0)))
                    .h(ht.max(gpui::px(0.0)))
                    .bg(dim)
            };
            div()
                .absolute()
                .inset_0()
                .child(shade(gpui::px(0.0), gpui::px(0.0), w, y0))
                .child(shade(gpui::px(0.0), y1, w, h - y1))
                .child(shade(gpui::px(0.0), y0, x0, y1 - y0))
                .child(shade(x1, y0, w - x1, y1 - y0))
                .child(tracked(
                    "tour-highlight",
                    // Tracked outside its border, so its bounds are the outline's.
                    div()
                        .absolute()
                        .left(x0)
                        .top(y0)
                        .w(hole.size.width)
                        .h(hole.size.height)
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(zpx(5.0))
                                .border_1()
                                .border_color(t.accent),
                        ),
                ))
        });
        // Tracker rects are window pixels; the chip's CSS-px offsets follow the zoom.
        let rem = window.rem_size();
        let css = |v: f32| zpx(v).to_pixels(rem);
        let also = anchored
            .and(also_rect)
            .zip(step.also.as_ref())
            .map(|(rect, also)| {
                let above = rect.origin.y > css(32.0);
                let outline = grow(rect, 2.0);
                let right = (viewport.width - (rect.origin.x + rect.size.width)).max(css(8.0));
                div()
                    .absolute()
                    .inset_0()
                    .child(
                        div()
                            .absolute()
                            .left(outline.origin.x)
                            .top(outline.origin.y)
                            .w(outline.size.width)
                            .h(outline.size.height)
                            .rounded(zpx(5.0))
                            .border_1()
                            .border_dashed()
                            .border_color(t.ink_dim),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(right)
                            .when(above, |el| el.top(rect.origin.y - css(28.0)))
                            .when(!above, |el| {
                                el.top(rect.origin.y + rect.size.height + css(6.0))
                            })
                            .px(zpx(6.0))
                            .py(zpx(2.0))
                            .rounded(zpx(3.0))
                            .border_1()
                            .border_color(t.edge)
                            .bg(t.panel)
                            .typed(Type::Meta)
                            .whitespace_nowrap()
                            .text_color(t.ink_2)
                            .child(also.label),
                    )
            });
        Some(
            div()
                .absolute()
                .inset_0()
                .child(probe)
                .when(intro, |el| {
                    el.child(div().absolute().inset_0().bg(scrim(cx)))
                })
                .children(highlight)
                .children(also)
                .child(coach)
                .into_any_element(),
        )
    }

    fn render_card(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let content = self.card();
        if !self.store.card_open || content.steps.is_empty() {
            return None;
        }
        let t = tokens(cx);
        let shown: Vec<&'static Step> = content.steps.clone();
        let since0 = shown[0].since;
        let intro = steps::card_intro(since0);
        let also = steps::also_new(since0);
        let header = div()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .pt(zpx(12.0))
            .pr(zpx(8.0))
            .pl(zpx(16.0))
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(card_label(&content)),
            )
            .child(div().flex_1())
            .child(tracked("whats-new-dismiss", {
                let shown = shown.clone();
                close_button("whats-new-dismiss", t).on_click(cx.listener(move |this, _, _, cx| {
                    this.update_store(cx, |s| s.dismiss_card(&shown))
                }))
            }));
        let lead_in = match &intro {
            Some(intro) => {
                let shown = shown.clone();
                div()
                    .px(zpx(16.0))
                    .pt(zpx(8.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(10.0))
                            .child(
                                div()
                                    .size(zpx(28.0))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(t.ink)
                                    .text_color(t.ink)
                                    .child(icon(Key::Lead, IconSize::Sm)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .typed(Type::H3)
                                    .text_color(t.ink)
                                    .child(intro.title),
                            ),
                    )
                    .child(
                        div()
                            .mt(zpx(10.0))
                            .typed(Type::Body)
                            .text_color(t.ink_2)
                            .child(intro.body),
                    )
                    .child(
                        div().mt(zpx(14.0)).child(tracked(
                            "whats-new-walkthrough",
                            sm_button("whats-new-walkthrough", true, true, Ground::Panel, t)
                                .h(zpx(32.0))
                                .px(zpx(12.0))
                                .gap(zpx(8.0))
                                .justify_center()
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.store.dismiss_card(&shown);
                                    this.take_the_tour(cx);
                                }))
                                .child(icon(Key::Run, IconSize::Xs))
                                .child("Take the 3-minute walkthrough"),
                        )),
                    )
                    .child(
                        div()
                            .mt(zpx(6.0))
                            .text_center()
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim)
                            .child(intro.note),
                    )
                    .child(
                        div()
                            .mt(zpx(14.0))
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child("ALSO NEW"),
                    )
            }
            None => div()
                .px(zpx(16.0))
                .pt(zpx(6.0))
                .pb(zpx(4.0))
                .typed(Type::Title)
                .text_color(t.ink)
                .child("New in this version"),
        };
        let rows = shown.iter().map(|step| {
            let id = step.id;
            let key = format!("whats-new-show:{id}");
            let all = shown.clone();
            let glyph = row_icon(id);
            div()
                .flex()
                .items_start()
                .gap(zpx(10.0))
                .border_t_1()
                .border_color(t.edge_2)
                .py(zpx(10.0))
                .child(
                    div()
                        .mt(zpx(1.0))
                        .text_color(t.ink_dim)
                        .child(icon(glyph, IconSize::Sm)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .typed(Type::Ui)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(steps::card_title(id).unwrap_or(step.title)),
                        )
                        .child(
                            div()
                                .mt(zpx(2.0))
                                .typed(Type::UiSm)
                                .text_color(t.ink_dim)
                                .child(steps::card_line(id).unwrap_or_default()),
                        ),
                )
                .child(tracked(
                    key.clone(),
                    div()
                        .id(SharedString::from(key))
                        .relative()
                        .h(zpx(24.0))
                        .px(zpx(8.0))
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded(zpx(3.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_2)
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_store(cx, |s| s.start(TourPath::WhatsNew, &all, Some(id)))
                        }))
                        .child("Show me"),
                ))
        });
        let n = shown.len();
        let footer = div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .pt(zpx(12.0))
            .pr(zpx(12.0))
            .pb(zpx(12.0))
            .pl(zpx(8.0))
            .child(tracked("whats-new-later", {
                let shown = shown.clone();
                text_button("whats-new-later", 28.0, t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_store(cx, |s| s.dismiss_card(&shown))
                    }))
                    .child("Later")
            }))
            .child(div().flex_1())
            .when(intro.is_none(), |el| {
                let all = shown.clone();
                el.child(tracked(
                    "whats-new-tour",
                    sm_button("whats-new-tour", true, true, Ground::Panel, t)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_store(cx, |s| s.start(TourPath::WhatsNew, &all, None))
                        }))
                        .child(icon(Key::Run, IconSize::Xs))
                        .child(format!("Take the {n}-step tour")),
                ))
            });
        let dismiss = shown.clone();
        Some(
            tracked(
                "whats-new",
                card_frame(t, cx)
                    .id("whats-new")
                    .track_focus(&self.card_focus)
                    .occlude()
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.update_store(cx, |s| s.dismiss_card(&dismiss));
                        }
                    }))
                    .child(header)
                    .child(
                        card_body("whats-new-body")
                            .child(lead_in)
                            .child(
                                div()
                                    .pr(zpx(12.0))
                                    .pl(zpx(16.0))
                                    .flex()
                                    .flex_col()
                                    .children(rows),
                            )
                            .children(also.map(|a| {
                                div()
                                    .border_t_1()
                                    .border_color(t.edge_2)
                                    .px(zpx(16.0))
                                    .pt(zpx(8.0))
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim)
                                    .child(format!("Also: {a}"))
                            })),
                    )
                    .child(footer),
            )
            .map(card_slot),
        )
    }

    fn render_release_card(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let entry = self.release_notes_shown()?.clone();
        let t = tokens(cx);
        let title = Some(entry.title())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("Hyprlayer {}", entry.version));
        let all = entry.all_notes();
        let header = div()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .pt(zpx(12.0))
            .pr(zpx(8.0))
            .pl(zpx(16.0))
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(release_label(&entry)),
            )
            .child(div().flex_1())
            .child(tracked(
                "release-notes-dismiss",
                close_button("release-notes-dismiss", t)
                    .on_click(cx.listener(|this, _, _, cx| this.dismiss_release_notes(cx))),
            ));
        let heading = div()
            .flex()
            .items_start()
            .gap(zpx(10.0))
            .px(zpx(16.0))
            .pt(zpx(8.0))
            .pb(zpx(12.0))
            .child(
                div()
                    .size(zpx(28.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(t.ink)
                    .text_color(t.ink)
                    .child(icon(Key::Update, IconSize::Sm)),
            )
            .child(
                div()
                    .min_w_0()
                    .pt(zpx(2.0))
                    .typed(Type::H3)
                    .text_color(t.ink)
                    .child(title),
            );
        let notes = all.iter().take(SHOWN_NOTES).map(|note| {
            div()
                .flex()
                .gap(zpx(8.0))
                .border_t_1()
                .border_color(t.edge_2)
                .py(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_2)
                .child(div().flex_none().text_color(t.ink_dim).child("•"))
                .child(div().min_w_0().child(note.to_string()))
        });
        let see_all = (all.len() > SHOWN_NOTES).then(|| {
            let nav = self.nav.clone();
            tracked(
                "release-notes-all",
                text_button("release-notes-all", 28.0, t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.see_all_release_notes(cx);
                        nav.update(cx, |n, cx| n.open_settings(Section::About, None, cx));
                    }))
                    .child("See all changes"),
            )
        });
        let tours = tracked(
            "release-notes-tours",
            sm_button("release-notes-tours", false, true, Ground::Panel, t)
                .on_click(cx.listener(|this, _, _, cx| this.show_feature_tours(cx)))
                .child(icon(Key::Run, IconSize::Xs))
                .child("Feature tours"),
        );
        let footer = div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .pt(zpx(4.0))
            .pr(zpx(12.0))
            .pb(zpx(12.0))
            .pl(zpx(8.0))
            .children(see_all)
            .child(div().flex_1())
            .child(tours);
        Some(
            tracked(
                "release-notes",
                card_frame(t, cx)
                    .id("release-notes")
                    .track_focus(&self.card_focus)
                    .occlude()
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.dismiss_release_notes(cx);
                        }
                    }))
                    .child(header)
                    .child(card_body("release-notes-body").child(heading).when(
                        !all.is_empty(),
                        |el| {
                            el.child(
                                div()
                                    .pr(zpx(12.0))
                                    .pb(zpx(4.0))
                                    .pl(zpx(16.0))
                                    .flex()
                                    .flex_col()
                                    .children(notes),
                            )
                        },
                    ))
                    .child(footer),
            )
            .map(card_slot),
        )
    }

    /// Shown in the status bar only while a tour is paused and none is active.
    pub fn resume_button(tour: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let this = tour.read(cx);
        let paused = this
            .store
            .paused()
            .filter(|_| !this.suspended && this.store.active().is_none())?;
        let t = tokens(cx);
        let total = paused.steps.len();
        let toggle = tour.clone();
        let button = tracked(
            "tour-resume",
            div()
                .id("tour-resume")
                .relative()
                .h(zpx(RESUME_HEIGHT))
                .px(zpx(8.0))
                .flex()
                .flex_none()
                .items_center()
                .gap(zpx(6.0))
                .rounded(zpx(3.0))
                .bg(t.panel_2)
                .typed(Type::Meta)
                .text_color(t.ink)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.6)))
                .on_click(move |_, _, cx| {
                    toggle.update(cx, |t, cx| {
                        t.resume_open = !t.resume_open;
                        cx.notify();
                    })
                })
                .child(icon(Key::History, IconSize::Xs))
                .child(div().whitespace_nowrap().child("Resume tour"))
                .child(
                    div()
                        .text_color(t.ink_dim)
                        .child(format!("{}/{total}", paused.index + 1)),
                ),
        );
        let row = |id: &'static str, label: &'static str, glyph: Option<Key>| {
            let strong = glyph.is_some();
            div()
                .id(id)
                .relative()
                .w_full()
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .rounded(zpx(3.0))
                .px(zpx(12.0))
                .py(zpx(8.0))
                .typed(Type::Ui)
                .text_color(if strong { t.ink } else { t.ink_2 })
                .when(strong, |el| {
                    el.bg(t.panel_2).font_weight(FontWeight::SEMIBOLD)
                })
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.5)))
                .children(glyph.map(|g| icon(g, IconSize::Xs)))
                .child(div().flex_1().child(label))
        };
        let (resume, restart, end) = (tour.clone(), tour.clone(), tour.clone());
        let (path, steps) = (paused.path, paused.steps.clone());
        let popover = this.resume_open.then(|| {
            card_frame(t, cx)
                .id("tour-resume-popover")
                .occlude()
                .absolute()
                .left(zpx(0.0))
                .bottom(zpx(RESUME_HEIGHT + RESUME_GAP))
                .w(zpx(300.0))
                .p(zpx(6.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(zpx(12.0))
                        .pt(zpx(6.0))
                        .pb(zpx(4.0))
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child(label(path, paused.index, total)),
                )
                .child(
                    div()
                        .px(zpx(12.0))
                        .pb(zpx(8.0))
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child(paused.step.title),
                )
                .child(tracked(
                    "tour-resume-resume",
                    row("tour-resume-resume", "Resume", Some(Key::Run))
                        .on_click(move |_, _, cx| resume.update(cx, |t, cx| t.resume(cx))),
                ))
                .child(tracked(
                    "tour-resume-restart",
                    row("tour-resume-restart", "Start over", None).on_click(move |_, _, cx| {
                        restart.update(cx, |t, cx| {
                            t.update_store(cx, |s| s.start(path, &steps, None))
                        })
                    }),
                ))
                .child(tracked(
                    "tour-resume-end",
                    row("tour-resume-end", "End the tour", None).on_click(move |_, _, cx| {
                        end.update(cx, |t, cx| t.update_store(cx, |s| s.end(Some(path))))
                    }),
                ))
        });
        Some(
            div()
                .relative()
                .flex()
                .items_center()
                .child(button)
                .children(popover.map(|popover| {
                    hyprlayer_ui::popover::layer(
                        hyprlayer_ui::popover::Layer::Page,
                        div().absolute().inset_0().child(popover).child(
                            // A sibling, so it centres on the button whatever its `n/m` width.
                            caret_glyph(Side::Top, t)
                                .left(relative(0.5))
                                .ml(zpx(-6.5))
                                .bottom(zpx(RESUME_HEIGHT + RESUME_GAP - 6.0)),
                        ),
                    )
                }))
                .into_any_element(),
        )
    }
}

impl Render for Tour {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().absolute().inset_0();
        if self.suspended {
            self.shown = None;
            return root;
        }
        let card = self
            .render_card(cx)
            .or_else(|| self.render_release_card(cx));
        // A closed card can't keep focus, or the shell's chords stop reaching it.
        if card.is_none() && self.card_focus.is_focused(window) {
            let shell = self.nav.read(cx).focus_handle(cx);
            window.defer(cx, move |window, cx| shell.focus(window, cx));
        }
        let step = self
            .frame(window, cx)
            .and_then(|frame| self.render_step(frame, window, cx));
        if step.is_none() {
            self.shown = None;
        }
        root.children(card).children(step)
    }
}

fn rect(b: Bounds<Pixels>) -> Value {
    json!([
        f32::from(b.origin.x),
        f32::from(b.origin.y),
        f32::from(b.size.width),
        f32::from(b.size.height)
    ])
}

pub(super) fn dump(tour: &Tour) -> Value {
    tour.shown.as_ref().map_or(Value::Null, |s| {
        json!({
            "notice": s.notice,
            "fix": s.fix.map(Fix::label),
            "anchored": s.anchored.map(rect),
            "also": s.also.map(rect),
            "side": s.placement.map(|p| p.side.name()),
            "placed": s.placement.map(|p| [p.left, p.top]),
            "intro": s.intro,
            "canAdvance": s.can_advance,
        })
    })
}
