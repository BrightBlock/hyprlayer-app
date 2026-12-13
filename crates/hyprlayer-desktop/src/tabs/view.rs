//! The pane grid: each leaf is a tab strip over the active tab's view.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    deferred, div, AnyElement, App, AppContext as _, Context, Div, DragMoveEvent, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use hyprlayer_core::settings::Engine;
use hyprlayer_models::{PtyAgent, PtyAgentState, SessionState, Stage};
use hyprlayer_ui::icon::{dot, icon, Key, Size};
use hyprlayer_ui::popover::context_menu_trigger;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::splitter::{self, Axis};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{anchor, menu_item, menu_row, sized_menu, tracked, tracked_with};
use hyprlayer_ui::type_scale::{chord_hint, Type, Typed as _};

use crate::features::session::composer;
use crate::features::terminal::{self as terminal, AgentState, TERMINAL};
use crate::features::{goals, settings, web};
use crate::keymap;
use crate::navigation::drawer::css;
use crate::navigation::Navigation;
use crate::tabs::seed;
use crate::tabs::tree::{can_split_extent, split_floor, Dir, Layout, Tab, SESSION};

/// Pane sizes by pane id.
pub(crate) type PaneSizes = Rc<RefCell<HashMap<u32, gpui::Size<Pixels>>>>;

/// A "Split pane" menu row: `ContextMenuItem` with its icon, chord and hint.
fn split_row(
    id: &'static str,
    label: &'static str,
    glyph: Key,
    chord: Option<String>,
    hint: Option<&'static str>,
    off: bool,
) -> PopupMenuItem {
    menu_row(id, move |cx| {
        let t = tokens(cx);
        div()
            .w_full()
            .when(off, |el| el.opacity(0.5))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .flex()
                            .text_color(t.ink_dim)
                            .child(icon(glyph, Size::Sm)),
                    )
                    .child(div().min_w_0().flex_1().child(label))
                    .children(
                        chord
                            .as_deref()
                            .map(|c| chord_hint(c).ml(zpx(8.0)).text_color(t.ink_dim)),
                    ),
            )
            .children(hint.map(|h| {
                div()
                    .mt(zpx(2.0))
                    .typed(Type::Ui)
                    .text_color(t.warn_ink)
                    .child(h)
            }))
            .into_any_element()
    })
    .disabled(off)
}

/// A dot's tone, named for the paint. `Working` is `--color-working` (`--color-research`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Working,
    Ok,
    Warn,
    Bad,
    Idle,
    /// The agent's process ended: a ring, so it doesn't read as an agent waiting for input.
    Ended,
}

impl Tone {
    /// `DOT_COLOR[describeState(state, streaming).tone]`.
    fn of(state: SessionState, streaming: bool) -> Self {
        match state {
            SessionState::Starting => Self::Working,
            SessionState::Running if streaming => Self::Working,
            SessionState::Running | SessionState::Completed => Self::Ok,
            SessionState::AwaitingPermission | SessionState::AwaitingQuestion => Self::Warn,
            SessionState::Crashed | SessionState::SpawnFailed => Self::Bad,
            SessionState::Idle | SessionState::Interrupted | SessionState::Killed => Self::Idle,
        }
    }

    /// Maps session status to tab badge state; `last_reply` tracks whether a turn has run.
    fn of_pty(agent: &PtyAgent) -> Self {
        match agent.state {
            PtyAgentState::Working => Self::Working,
            PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => Self::Warn,
            PtyAgentState::Idle if agent.last_reply.is_some() => Self::Ok,
            PtyAgentState::Exited => Self::Ended,
            _ => Self::Idle,
        }
    }

    /// `AgentStateDot`'s `STATE_TOKEN`.
    fn of_detected(state: AgentState) -> Self {
        match state {
            AgentState::Working => Self::Working,
            AgentState::Blocked => Self::Warn,
            AgentState::Done => Self::Ok,
            AgentState::Idle => Self::Idle,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Bad => "bad",
            Self::Idle => "idle",
            Self::Ended => "ended",
        }
    }

    fn color(self, t: &Tokens) -> Hsla {
        match self {
            Self::Working => t.stages.research,
            Self::Ok => t.ok,
            Self::Warn => t.warn,
            Self::Bad => t.bad,
            Self::Idle | Self::Ended => t.ink_dim.opacity(0.5),
        }
    }
}

/// The pill's dot; `SessionTabDot` carries `ml-0.5`, `PtyTabDot` nothing. Its id names the tone.
fn tab_dot(paint: (Tone, bool), pane: u32, tab: u32, nudge: bool, t: &Tokens) -> AnyElement {
    let (tone, pulse) = paint;
    let id = format!("tab-dot:{pane}:{tab}:{}", tone.name());
    tracked(
        id,
        div()
            .relative()
            .flex_none()
            .when(nudge, |el| el.ml(zpx(2.0)))
            .child(match tone {
                Tone::Ended => div()
                    .size(zpx(6.0))
                    .rounded_full()
                    .border_1()
                    .border_color(tone.color(t))
                    .into_any_element(),
                _ => dot(zpx(6.0), tone.color(t), pulse).into_any_element(),
            }),
    )
    .into_any_element()
}

/// What a tab's dot paints: its tone, and whether it pulses. Only `PtyTabDot` carries
/// `animate-work-pulse`; `SessionTabDot` is a still dot in the state's colour.
pub(crate) fn tab_dot_paint(
    nav: &Navigation,
    workstream: &str,
    tab: &Tab,
    cx: &App,
) -> Option<(Tone, bool)> {
    match tab.spec.kind.as_str() {
        SESSION => (nav.tab_session(workstream, tab, cx))
            .map(|(state, streaming)| (Tone::of(state, streaming), false)),
        // `PtyTabDot` falls back to idle, so an agent tab has a dot before it launches.
        // Hooks report a hooked agent's state; an unhooked one's is read from its output.
        TERMINAL if terminal::is_agent_tab(&tab.spec) => {
            let listed = nav.tab_pty_agent(workstream, tab, cx);
            let tone = match (
                listed.as_ref().filter(|a| a.hooked),
                nav.tab_detected(workstream, tab.id, cx),
            ) {
                (Some(agent), _) => Tone::of_pty(agent),
                (None, Some(state)) => Tone::of_detected(state),
                (None, None) => listed.as_ref().map_or(Tone::Idle, Tone::of_pty),
            };
            // A tab left on an ended process, unless the server runs the agent again.
            let running = listed
                .as_ref()
                .is_some_and(|a| a.state != PtyAgentState::Exited);
            let tone = if nav.tab_exited(workstream, tab.id, cx) && !running {
                Tone::Ended
            } else {
                tone
            };
            Some((tone, tone == Tone::Working))
        }
        _ => None,
    }
}

/// An engine's `accentToken` as a colour.
fn accent(token: &str, t: &Tokens) -> Hsla {
    match token {
        "--color-validate" => t.stages.validate,
        "--color-brand" => t.brand,
        "--color-commit" => t.commit,
        _ => t.accent,
    }
}

/// `SessionTabIcon`: the stage's icon on its badge.
fn mode_tile(stage: Stage, t: &Tokens) -> Div {
    let (bg, ink) = composer::mode_tone(stage, t);
    div()
        .flex_none()
        .p(zpx(2.0))
        .rounded(zpx(4.0))
        .bg(bg)
        .text_color(ink)
        .child(icon(composer::mode_icon(stage), Size::Md))
}

/// `EngineGlyph`: the engine's character in its `accentToken`'s colour; its id names the engine.
fn engine_glyph(engine: &Engine, tab: u32, t: &Tokens) -> AnyElement {
    let color = accent(&engine.accent_token, t);
    tracked_with(
        || format!("tab-engine:{tab}:{}", engine.id),
        div()
            .relative()
            .flex_none()
            .typed(Type::UiSm)
            .text_color(color)
            .child(SharedString::from(engine.glyph.clone())),
    )
    .into_any_element()
}

/// `behavior: "smooth"`: about the browser's smooth scroll.
/// A split handle's drag, naming the split by its path from the root.
struct ResizeSplit(Vec<bool>);

/// Where a split drag started: its ratio, and the pointer along the split's axis in CSS px.
#[derive(Clone, Copy)]
pub(crate) struct SplitFrom {
    ratio: f32,
    at: f32,
}

const GLIDE: Duration = Duration::from_millis(300);

/// A tab strip's scroll in flight, as `scrollBy` and `scrollIntoView` glide it.
#[derive(Clone, Copy)]
pub(crate) struct Glide {
    from: f32,
    to: f32,
    start: Instant,
}

impl Glide {
    /// The x offset at `now`, and whether it has arrived.
    fn at(&self, now: Instant) -> (f32, bool) {
        let t = (now.saturating_duration_since(self.start).as_secs_f32() / GLIDE.as_secs_f32())
            .min(1.0);
        let eased = match t < 0.5 {
            true => 4.0 * t * t * t,
            false => 1.0 - (2.0 - 2.0 * t).powi(3) / 2.0,
        };
        (self.from + (self.to - self.from) * eased, t >= 1.0)
    }
}

/// The tab strip and its buttons' narrowest width beside the pane's badges: room for one tab's
/// title next to the new-tab and preview buttons.
const STRIP_MIN: f32 = 200.0;

/// The new-tab and preview buttons (`32px` each) plus their two `4px` gaps inside the strip's row.
const STRIP_BUTTONS: f32 = 32.0 * 2.0 + 4.0 * 2.0;

/// `scrollIntoView({ inline: "nearest" })`'s offset for tab `at` of `count`, once the strip has
/// laid out all of them.
fn reveal_offset(handle: &gpui::ScrollHandle, at: usize, count: usize) -> Option<f32> {
    let laid_out = count
        .checked_sub(1)
        .is_some_and(|last| handle.bounds_for_item(last).is_some())
        && handle.bounds_for_item(count).is_none();
    let item = handle.bounds_for_item(at).filter(|_| laid_out)?;
    let view = handle.bounds();
    let x = f32::from(handle.offset().x);
    let (left, right) = (f32::from(item.left()), f32::from(item.right()));
    let (start, end) = (f32::from(view.left()), f32::from(view.right()));
    let to = match () {
        _ if right - left > end - start || left + x < start => start - left,
        _ if right + x > end => end - right,
        _ => x,
    };
    Some(to.clamp(-f32::from(handle.max_offset().x), 0.0))
}

/// The active tab's pill width as last laid out.
fn pill_width(handle: &gpui::ScrollHandle, at: Option<usize>) -> Option<f32> {
    at.and_then(|at| handle.bounds_for_item(at))
        .map(|b| f32::from(b.size.width))
}

/// `strip_button` as a `Button`, which a dropdown menu needs. A `Button` with a child pads its
/// sides at any size and clips the child to what is left, so this one takes no padding.
fn strip_menu_button(id: String, key: Key, t: Tokens) -> Button {
    Button::new(SharedString::from(id))
        .ghost()
        .size(zpx(32.0))
        .p_0()
        .rounded(gpui::px(3.0))
        .text_color(t.ink_dim)
        .child(icon(key, Size::Md))
}

/// `IconButton`.
fn strip_button(id: String, t: Tokens) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .relative()
        .flex_none()
        .size(zpx(32.0))
        .rounded(zpx(3.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(t.ink_dim)
        .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
}

impl Navigation {
    /// `SessionTabIcon` for agent tabs, an `EngineGlyph` for PTY agents, else the viewer's icon.
    fn tab_icon(&self, workstream: &str, tab: &Tab, cx: &App) -> AnyElement {
        let spec = &tab.spec;
        let t = tokens(cx);
        // Keep viewer icons in `text-ink-dim`; only the label takes the pill's ink.
        let plain = |key: Key| {
            div()
                .flex_none()
                .text_color(t.ink_dim)
                .child(icon(key, Size::Sm))
                .into_any_element()
        };
        match spec.kind.as_str() {
            SESSION => {
                // An unstarted tab's mode is its own composer's, not the workstream's stage.
                let stage = spec
                    .key
                    .as_deref()
                    .and_then(|id| {
                        self.sessions.read(cx).last().and_then(|list| {
                            list.iter()
                                .find(|a| a.session.id == id)
                                .map(|a| a.session.stage)
                        })
                    })
                    .or_else(|| self.tab_stage(workstream, tab, cx))
                    .unwrap_or(Stage::General);
                tracked_with(
                    || format!("tab-mode:{}:{}", tab.id, stage.as_str()),
                    mode_tile(stage, &t).relative(),
                )
                .into_any_element()
            }
            TERMINAL => {
                match terminal::glyph_engine(spec, self.tab_pty_agent(workstream, tab, cx).as_ref())
                {
                    Some(id) => {
                        let settings = self.app_settings(cx);
                        let engine = terminal::engine(&id, settings.as_ref());
                        engine_glyph(&engine, tab.id, &t)
                    }
                    None => plain(Key::Terminal),
                }
            }
            goals::KIND => plain(Key::Goal),
            web::KIND => plain(Key::Globe),
            _ => plain(Key::Doc),
        }
    }

    /// Steps every gliding strip once per frame, so a 165 Hz display glides at 165 Hz; it ends with them.
    pub(crate) fn drive_glides(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_glides {
            return;
        }
        self.tab_glides = true;
        self.glide_frame(window, cx);
    }

    fn glide_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.on_next_frame(window, |this, window, cx| {
            let now = cx.background_executor().now();
            // Steps the offsets here, not in render, which a clamped offset would loop.
            let going = (this.tab_scroll.values_mut()).fold(false, |going, s| {
                let Some(glide) = s.glide else {
                    return going;
                };
                let (x, arrived) = glide.at(now);
                let y = s.handle.offset().y;
                s.handle.set_offset(gpui::point(gpui::px(x), y));
                if arrived {
                    s.glide = None;
                }
                going || !arrived
            });
            match going {
                true => this.glide_frame(window, cx),
                false => this.tab_glides = false,
            }
            cx.notify();
        });
    }

    /// `addShellToPane`: a new agent tab in `pane`, a PTY of `engine`'s or else a native chat.
    fn add_agent(
        &mut self,
        workstream: &str,
        pane: u32,
        engine: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let tabs = self.tabs(workstream);
        if !tabs.focus_pane(pane) {
            return;
        }
        let title = tabs.new_agent_title();
        tabs.append(seed::agent(engine, title));
        self.save();
        cx.notify();
    }

    /// `ProjectPage`'s new-agent menu under the multiplexer: every enabled engine in settings'
    /// order, the default marked with New Agent Tab's chord, then Native chat and Configure engines….
    fn new_agent_menu(
        &mut self,
        workstream: &str,
        pane: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let nav = cx.entity();
        let ws = workstream.to_string();
        let title = self
            .workstream(workstream, cx)
            .map_or_else(|| "workstream".to_string(), |w| w.item.title);
        let settings = self.app_settings(cx);
        let m = settings
            .as_ref()
            .map(|s| settings::cli_agents::resolved(&s.multiplexer))
            .unwrap_or_default();
        let enabled: Vec<Engine> = m.engines.iter().filter(|e| e.enabled).cloned().collect();
        let default = (m.engines.iter())
            .find(|e| e.id == m.default_engine_id && e.enabled)
            .or_else(|| enabled.first())
            .or_else(|| m.engines.first())
            .map(|e| e.id.clone());
        let chord = keymap::shown_chord("tab.new", cx);
        let id = format!("tab-new:{pane}");
        let button = strip_menu_button(id.clone(), Key::Add, t).dropdown_menu_with_anchor(
            gpui::Anchor::TopLeft,
            move |menu, window, _| {
                let spawn = |engine: Option<String>| {
                    let (nav, ws) = (nav.clone(), ws.clone());
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        nav.update(cx, |n, cx| n.add_agent(&ws, pane, engine.as_deref(), cx))
                    }
                };
                let heading = title.clone();
                let menu = sized_menu(menu, window).item(
                    PopupMenuItem::element(move |_, cx| {
                        let t = tokens(cx);
                        tracked(
                            "menu:new-agent:title",
                            div()
                                .relative()
                                .flex_1()
                                .mx(zpx(-8.0))
                                .px(zpx(8.0))
                                .pt(zpx(2.0))
                                .pb(zpx(4.0))
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child(format!("New agent in {heading}")),
                        )
                    })
                    .disabled(true),
                );
                let menu = enabled.iter().fold(menu, |menu, engine| {
                    let marked = (default.as_deref() == Some(engine.id.as_str()))
                        .then(|| chord.clone())
                        .flatten();
                    let row = engine.clone();
                    menu.item(
                        menu_row(format!("menu:new-agent:{}", engine.id), move |cx| {
                            let t = tokens(cx);
                            div()
                                .flex()
                                .w_full()
                                .items_center()
                                .gap(zpx(8.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .typed(Type::Body)
                                        .text_color(accent(&row.accent_token, &t))
                                        .child(SharedString::from(row.glyph.clone())),
                                )
                                .child(div().min_w_0().flex_1().truncate().child(row.label.clone()))
                                .children(marked.clone().map(|chord| {
                                    tracked_with(
                                        || format!("menu:new-agent:{}:default", row.id),
                                        div()
                                            .relative()
                                            .typed(Type::Meta)
                                            .text_color(t.ink_dim)
                                            .child(chord),
                                    )
                                }))
                                .into_any_element()
                        })
                        .on_click(spawn(Some(engine.id.clone()))),
                    )
                });
                let configure = nav.clone();
                menu.item(PopupMenuItem::separator())
                    .item(
                        menu_row("menu:new-agent:chat", |cx| {
                            let t = tokens(cx);
                            div()
                                .flex()
                                .w_full()
                                .items_center()
                                .gap(zpx(8.0))
                                .child(mode_tile(Stage::General, &t))
                                .child(div().min_w_0().flex_1().truncate().child("Native chat"))
                                .into_any_element()
                        })
                        .on_click(spawn(None)),
                    )
                    .item(PopupMenuItem::separator())
                    .item(
                        menu_item("menu:new-agent:configure", "Configure engines…").on_click(
                            move |_, _, cx| {
                                configure.update(cx, |n, cx| {
                                    n.open_settings(settings::Section::CliAgents, None, cx)
                                })
                            },
                        ),
                    )
            },
        );
        tracked(id, div().relative().child(button)).into_any_element()
    }

    fn split_menu(
        &mut self,
        workstream: &str,
        pane: u32,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + Clone + 'static
    {
        let nav = cx.entity();
        let ws: Rc<str> = workstream.into();
        let multi = self.tabs(workstream).layout.leaves().len() > 1;
        let zoomed = self.zoomed(workstream) == Some(pane);
        move |menu, window, cx| {
            let act =
                |run: fn(&mut Navigation, &str, u32, &mut Window, &mut Context<Navigation>)| {
                    let (nav, ws) = (nav.clone(), ws.clone());
                    move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                        nav.update(cx, |n, cx| {
                            n.tabs(&ws).focus_pane(pane);
                            run(n, &ws, pane, window, cx)
                        })
                    }
                };
            let split = |id, label, glyph, chord, dir| {
                let room = nav.read(cx).can_split(pane, dir, window);
                let hint = (!room).then_some("Not enough room");
                split_row(
                    id,
                    label,
                    glyph,
                    keymap::shown_chord(chord, cx),
                    hint,
                    !room,
                )
            };
            let right = split(
                "menu:split:right",
                "Split right",
                Key::Split,
                "tab.toggleSplit",
                Dir::Row,
            );
            let down = split(
                "menu:split:down",
                "Split down",
                Key::SplitDown,
                "pane.splitDown",
                Dir::Col,
            );
            let close = split_row(
                "menu:split:close",
                "Close pane (keep tabs)",
                Key::Close,
                keymap::shown_chord("pane.close", cx),
                None,
                !multi,
            );
            let (label, glyph) = match zoomed {
                true => ("Restore split view", Key::PaneRestore),
                false => ("Expand pane", Key::PaneZoom),
            };
            let zoom = multi.then(|| split_row("menu:split:zoom", label, glyph, None, None, false));
            let menu = sized_menu(menu, window)
                .item(right.on_click(act(|n, _, _, w, cx| n.on_split(Dir::Row, w, cx))))
                .item(down.on_click(act(|n, _, _, w, cx| n.on_split(Dir::Col, w, cx))));
            let menu = zoom.into_iter().fold(menu, |menu, row| {
                menu.item(row.on_click(act(|n, ws, pane, _, cx| n.toggle_zoom(ws, pane, cx))))
            });
            menu.item(PopupMenuItem::separator())
                .item(close.on_click(act(|n, _, pane, _, cx| {
                    n.tab_command(cx, |t| t.merge_pane(pane))
                })))
        }
    }

    /// `canSplit`: whether the painted pane has room for another beside it.
    pub(crate) fn can_split(&self, pane: u32, dir: Dir, window: &Window) -> bool {
        // An expanded pane paints over the whole area; its room is still its place in the layout.
        let (w, h) = (self.zoom.as_ref())
            .filter(|(_, zoomed)| *zoomed == pane)
            .and_then(|(ws, _)| self.state.tabs.get(ws)?.layout.share(pane))
            .unwrap_or((1.0, 1.0));
        self.pane_sizes.borrow().get(&pane).is_some_and(|size| {
            let extent = match dir {
                Dir::Row => size.width * w,
                Dir::Col => size.height * h,
            };
            can_split_extent(css(window, extent))
        })
    }

    /// `maximized`: the one pane shown, until focus leaves it or its split goes.
    pub(crate) fn zoomed(&mut self, workstream: &str) -> Option<u32> {
        let pane = (self.zoom.as_ref().filter(|(ws, _)| ws == workstream))?.1;
        let tabs = self.tabs(workstream);
        let held = tabs.focused == pane && tabs.layout.leaves().len() > 1;
        if !held {
            self.zoom = None;
        }
        held.then_some(pane)
    }

    fn toggle_zoom(&mut self, workstream: &str, pane: u32, cx: &mut Context<Self>) {
        self.zoom = match self.zoomed(workstream) == Some(pane) {
            true => None,
            false => Some((workstream.to_string(), pane)),
        };
        cx.notify();
    }

    pub fn render_panes(
        &mut self,
        workstream: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.seeded(workstream, cx) {
            return div().size_full().into_any_element();
        }
        let layout = match self.zoomed(workstream) {
            Some(pane) => Layout::Leaf(pane),
            None => self.tabs(workstream).layout.clone(),
        };
        self.render_layout(workstream, &layout, Vec::new(), window, cx)
    }

    /// `startSplitResize`: the divider moves with the pointer from where the drag took hold,
    /// keeping both sides' floors; a side already under its floor may stay there.
    fn drag_split(
        &mut self,
        workstream: &str,
        drag: &DragMoveEvent<ResizeSplit>,
        path: &[bool],
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.split_from.filter(|_| drag.drag(cx).0 == path) else {
            return;
        };
        let Some(Layout::Split { dir, a, b, .. }) = self.tabs(workstream).layout.node(path) else {
            return;
        };
        let (at, extent) = match dir {
            Dir::Row => (drag.event.position.x, drag.bounds.size.width),
            Dir::Col => (drag.event.position.y, drag.bounds.size.height),
        };
        let size = css(window, extent);
        let (min_a, min_b) = (a.min_extent(*dir), b.min_extent(*dir));
        let floor_a = split_floor(size, min_a, min_b);
        let floor_b = split_floor(size, min_b, min_a);
        let start = from.ratio * size;
        let moved = (start + css(window, at) - from.at)
            .clamp(floor_a.min(start), (size - floor_b).max(floor_a).max(start));
        self.tabs(workstream).set_ratio(path, moved / size.max(1.));
        cx.notify();
    }

    fn end_split_drag(&mut self) {
        if self.split_from.take().is_some() {
            self.save();
        }
    }

    fn render_layout(
        &mut self,
        workstream: &str,
        layout: &Layout,
        path: Vec<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match layout {
            Layout::Leaf(pane) => self.render_pane(workstream, *pane, window, cx),
            Layout::Split { dir, ratio, a, b } => {
                let edge = tokens(cx).edge;
                let child = |right: bool| [path.as_slice(), &[right]].concat();
                let a = self.render_layout(workstream, a, child(false), window, cx);
                let b = self.render_layout(workstream, b, child(true), window, cx);
                let side = |el: AnyElement, share: f32| {
                    div()
                        .flex_basis(zpx(0.0))
                        .flex_grow(share)
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .child(el)
                };
                let key: String = path.iter().map(|&r| if r { 'b' } else { 'a' }).collect();
                let id = format!("split-resize:{key}");
                let dragged = ResizeSplit(path.clone());
                let axis = match dir {
                    Dir::Row => Axis::X,
                    Dir::Col => Axis::Y,
                };
                let strip = splitter::handle(id.clone(), axis)
                    .absolute()
                    .occlude()
                    .map(|el| match dir {
                        Dir::Row => el.top_0().bottom_0().left(zpx(-4.0)),
                        Dir::Col => el.left_0().right_0().top(zpx(-4.0)),
                    })
                    .on_mouse_down(MouseButton::Left, {
                        let (ratio, dir) = (*ratio, *dir);
                        cx.listener(move |this, e: &MouseDownEvent, window, _| {
                            let at = match dir {
                                Dir::Row => e.position.x,
                                Dir::Col => e.position.y,
                            };
                            this.split_from = Some(SplitFrom {
                                ratio,
                                at: css(window, at),
                            });
                        })
                    })
                    .on_drag(dragged, |_, _, _, cx| cx.new(|_| gpui::Empty));
                let line = div()
                    .relative()
                    .flex_none()
                    .bg(edge)
                    .map(|el| match dir {
                        Dir::Row => el.w(zpx(1.0)),
                        Dir::Col => el.h(zpx(1.0)),
                    })
                    .child(deferred(tracked(id, strip)));
                let ws = workstream.to_string();
                div()
                    .size_full()
                    .flex()
                    .map(|el| match dir {
                        Dir::Row => el.flex_row(),
                        Dir::Col => el.flex_col(),
                    })
                    .on_drag_move::<ResizeSplit>(cx.listener(move |this, e, window, cx| {
                        this.drag_split(&ws, e, &path, window, cx)
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.end_split_drag()),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.end_split_drag()),
                    )
                    .child(side(a, *ratio))
                    .child(line)
                    .child(side(b, 1.0 - ratio))
                    .into_any_element()
            }
        }
    }

    fn render_pane(
        &mut self,
        workstream: &str,
        pane: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let tabs = self.tabs(workstream).clone();
        let focused = tabs.focused == pane && tabs.layout.leaves().len() > 1;
        let pane_focused = tabs.focused == pane || tabs.layout.leaves().len() <= 1;
        let tab = tabs.active_in(pane).cloned();
        let active = tab.as_ref().map(|tab| tab.id);
        let body = tab
            .as_ref()
            .map(|tab| self.tab_view(workstream, tab, window, cx));
        if tabs.focused == pane {
            self.follow_focus(workstream, tab.as_ref(), body.as_ref(), window, cx);
        }
        let closable = tabs.layout.leaves().len() > 1 || tabs.in_pane(pane).len() > 1;
        // `ScrollableTabStrip` brings the active tab into view when it changes.
        let (scroll, room) = {
            let count = tabs.in_pane(pane).len();
            let now = cx.background_executor().now();
            let scroller = self
                .tab_scroll
                .entry((workstream.to_string(), pane))
                .or_default();
            let mut glides = false;
            let at = (tabs.in_pane(pane).iter()).position(|t| Some(t.id) == active);
            let width = f32::from(scroller.handle.bounds().size.width);
            let resized = (scroller.width.replace(width)).is_some_and(|w| (w - width).abs() > 0.5);
            let pill = pill_width(&scroller.handle, at);
            let regrown = (std::mem::replace(&mut scroller.pill, pill))
                .zip(pill)
                .is_some_and(|(w, p)| (w - p).abs() > 0.5);
            if scroller.shown != active {
                scroller.shown = active;
                let handle = &scroller.handle;
                // A tab the strip has yet to lay out, a new one or the first shown, jumps in.
                match at.map(|at| (at, reveal_offset(handle, at, count))) {
                    Some((_, Some(to))) => {
                        let from = f32::from(handle.offset().x);
                        if (to - from).abs() > 0.5 {
                            scroller.glide = Some(Glide {
                                from,
                                to,
                                start: now,
                            });
                            glides = true;
                        }
                    }
                    Some((at, None)) => handle.scroll_to_item(at),
                    None => {}
                }
            } else if resized || regrown {
                // A resize, of the strip or of the active tab (a retitle), brings the active tab back
                // into view at once, not as a glide. A glide set out for the old strip width, as when
                // the new tab's badge narrows it, ends here; one for a pill restyled active re-aims.
                let handle = &scroller.handle;
                if let Some(to) = at.and_then(|at| reveal_offset(handle, at, count)) {
                    match scroller.glide.as_mut().filter(|_| !resized) {
                        Some(glide) => glide.to = to,
                        None => {
                            scroller.glide = None;
                            handle.set_offset(gpui::point(gpui::px(to), handle.offset().y));
                        }
                    }
                }
            }
            let handle = scroller.handle.clone();
            let room = scroller.room.clone();
            if glides {
                self.drive_glides(window, cx);
            }
            (handle, room)
        };
        let overflow = |handle: &gpui::ScrollHandle| {
            let (at, span) = (handle.offset().x, handle.max_offset().x);
            (f32::from(at) < -1.0, f32::from(span + at) > 1.0)
        };
        // Read before the strip lays out, so it is the last frame's.
        let edges = overflow(&scroll);
        let first = tabs.layout.leaves().first() == Some(&pane);
        // Cap the active pill to the strip's available room, not `scroll.bounds().size.width`,
        // which shrink-wraps the tabs and would ratchet a lone tab to its own previous width.
        let fit = room.get().filter(|w| *w >= gpui::px(1.0));
        let strip: Vec<_> = tabs
            .in_pane(pane)
            .into_iter()
            .map(|tab| {
                let (id, ws) = (tab.id, workstream.to_string());
                let nudge = tab.spec.kind == SESSION;
                let dot = (tab_dot_paint(self, workstream, tab, cx))
                    .map(|paint| tab_dot(paint, pane, id, nudge, &t));
                let key: SharedString = format!("tab:{pane}:{id}").into();
                let selected = active == Some(id);
                let group = key.clone();
                let close = closable.then(|| {
                    let (ws, close_id) = (workstream.to_string(), format!("tab-close:{pane}:{id}"));
                    tracked(
                        close_id.clone(),
                        div()
                            .id(SharedString::from(close_id))
                            .relative()
                            .flex_none()
                            .size(zpx(18.0))
                            .rounded(zpx(3.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(t.ink_dim)
                            .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                            .when(!selected, |el| {
                                el.invisible().group_hover(group.clone(), |s| s.visible())
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.tabs(&ws).focus_tab(id);
                                this.archive_active_tab(window, cx);
                            }))
                            .child(icon(Key::Close, Size::Sm)),
                    )
                });
                tracked(
                    key.clone(),
                    anchor(
                        key.clone(),
                        div()
                            .id(key.clone())
                            .group(key)
                            .relative()
                            .flex_none()
                            .h(zpx(28.0))
                            .pl(zpx(10.0))
                            .pr(zpx(if closable { 4.0 } else { 10.0 }))
                            .flex()
                            .items_center()
                            .gap(zpx(6.0))
                            .rounded(zpx(3.0))
                            .border_1()
                            .cursor_pointer()
                            .typed(Type::Ui)
                            .map(|el| match (selected, pane_focused) {
                                (false, _) => el
                                    .border_color(gpui::transparent_black())
                                    .bg(t.panel_2)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.ink_dim)
                                    .hover(move |s| s.text_color(t.ink)),
                                (true, true) => el
                                    .border_color(t.edge)
                                    .bg(t.panel)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .shadow_sm(),
                                (true, false) => el
                                    .border_color(t.edge)
                                    .bg(t.panel)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.ink_2),
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.tabs(&ws).focus_tab(id);
                                this.save();
                                cx.notify();
                            }))
                            // The active pill fits the strip's viewport, its title truncating, so
                            // a strip narrower than the pill still shows the whole of it.
                            .when_some(fit.filter(|_| selected), |el, w| el.max_w(w))
                            .child(self.tab_icon(workstream, tab, cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .max_w(zpx(160.0))
                                    .truncate()
                                    .child(tab.spec.title.clone()),
                            )
                            .children(dot)
                            .children(close),
                        cx,
                    ),
                )
            })
            .collect();
        let add_ws = workstream.to_string();
        let multiplexed = self.app_settings(cx).is_some_and(|s| s.multiplexer.enabled);
        let new_tab = match multiplexed {
            true => self.new_agent_menu(workstream, pane, cx),
            false => tracked_with(
                || format!("tab-new:{pane}"),
                strip_button(format!("tab-new:{pane}"), t)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let engine = this.new_tab_engine(cx);
                        this.add_agent(&add_ws, pane, engine.as_deref(), cx);
                    }))
                    .child(icon(Key::Add, Size::Md)),
            )
            .into_any_element(),
        };
        let web_ws = workstream.to_string();
        let preview = tracked_with(
            || format!("tab-preview:{pane}"),
            strip_button(format!("tab-preview:{pane}"), t)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.open_web_preview(&web_ws, pane, cx)),
                )
                .child(icon(Key::Globe, Size::Md)),
        );
        // `ScrollableTabStrip`'s chevrons, over each overflowing edge. `max_offset` is last
        // paint's, so this measures again after the strip lays out and repaints on a change.
        let active_at = (tabs.in_pane(pane).iter()).position(|t| Some(t.id) == active);
        let settle = {
            let handle = scroll.clone();
            let width = handle.bounds().size.width;
            let pill = pill_width(&handle, active_at);
            gpui::canvas(
                move |_, _, cx: &mut App| {
                    if overflow(&handle) != edges
                        || handle.bounds().size.width != width
                        || pill_width(&handle, active_at) != pill
                    {
                        cx.refresh_windows();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        let chevrons: Vec<AnyElement> = [(true, Key::ChevronLeft), (false, Key::ChevronRight)]
            .into_iter()
            .filter(|(back, _)| if *back { edges.0 } else { edges.1 })
            .map(|(back, key)| {
                let id = format!("tab-scroll-{}:{pane}", if back { "left" } else { "right" });
                let at = (workstream.to_string(), pane);
                tracked(
                    id.clone(),
                    div()
                        .id(SharedString::from(id))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .map(|el| if back { el.left_0() } else { el.right_0() })
                        .flex()
                        .items_center()
                        .pl(zpx(if back { 4.0 } else { 24.0 }))
                        .pr(zpx(if back { 24.0 } else { 4.0 }))
                        .bg(gpui::linear_gradient(
                            if back { 90.0 } else { 270.0 },
                            gpui::linear_color_stop(t.panel, 0.5),
                            gpui::linear_color_stop(t.panel.opacity(0.0), 1.0),
                        ))
                        .cursor_pointer()
                        .text_color(t.ink_dim)
                        .hover(move |s| s.text_color(t.ink))
                        // It sits over the pills, which must not take the click as a select.
                        .occlude()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            let start = cx.background_executor().now();
                            let Some(s) = this.tab_scroll.get_mut(&at) else {
                                return;
                            };
                            let h = &s.handle;
                            let step = f32::from(h.bounds().size.width) * 0.7;
                            let from = f32::from(h.offset().x);
                            // A click mid-glide steps on from where that glide was headed.
                            let base = s.glide.map_or(from, |g| g.to);
                            let to = (base + if back { step } else { -step })
                                .clamp(-f32::from(h.max_offset().x), 0.0);
                            s.glide = Some(Glide { from, to, start });
                            this.drive_glides(window, cx);
                        }))
                        .child(icon(key, Size::Md)),
                )
                .into_any_element()
            })
            .collect();
        let menu = self.split_menu(workstream, pane, cx);
        let split_id = format!("tab-split:{pane}");
        let split = tracked(
            split_id.clone(),
            div().relative().child(
                strip_menu_button(split_id, Key::Split, t)
                    .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, menu.clone()),
            ),
        );
        let body = div().flex_1().min_h_0().map(|el| match body {
            Some(body) => el.child(body),
            None => el
                .flex()
                .items_center()
                .justify_center()
                .typed(Type::Body)
                .text_color(t.ink_dim)
                .child("No agent in this pane"),
        });
        let body = if tab
            .as_ref()
            .is_some_and(|tab| matches!(tab.spec.kind.as_str(), TERMINAL | web::KIND))
        {
            body.into_any_element()
        } else {
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .id(("pane-menu", pane as usize))
                        .context_menu(menu),
                )
                .child(context_menu_trigger(body))
                .into_any_element()
        };
        let close_pane = (tabs.layout.leaves().len() > 1).then(|| {
            let id = format!("tab-close-pane:{pane}");
            tracked(
                id.clone(),
                strip_button(id, t)
                    .tooltip(|window, cx| {
                        Tooltip::new("Close pane and end its agents").build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.close_pane(pane, cx)))
                    .child(icon(Key::Close, Size::Sm)),
            )
        });
        let measure_room = gpui::canvas(
            move |bounds, window, cx: &mut App| {
                let next = (bounds.size.width - zpx(STRIP_BUTTONS).to_pixels(window.rem_size()))
                    .max(gpui::px(0.0));
                let prev = room.replace(Some(next));
                let changed = match (prev, next >= gpui::px(1.0)) {
                    (Some(p), true) => (p - next).abs() > gpui::px(0.5),
                    (None, true) => true,
                    (Some(p), false) => p >= gpui::px(1.0),
                    (None, false) => false,
                };
                if changed {
                    cx.refresh_windows();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        let sizes = self.pane_sizes.clone();
        let measure = gpui::canvas(
            move |bounds, _, _| {
                sizes.borrow_mut().insert(pane, bounds.size);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        tracked_with(
            || format!("pane:{pane}"),
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .min_w_0()
                .child(measure)
                .child(
                    div()
                        .h(zpx(40.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(zpx(12.0))
                        .map(|el| {
                            if first {
                                el.pl(zpx(20.0)).pr(zpx(10.0))
                            } else {
                                el.px(zpx(12.0))
                            }
                        })
                        .bg(t.panel)
                        .border_b_1()
                        .border_color(if focused {
                            t.accent.opacity(0.5)
                        } else {
                            t.edge
                        })
                        // `ScrollableTabStrip`: the tabs scroll, the buttons after them stay put.
                        // No basis of its own: it takes what the badges leave, down to its floor,
                        // and only then do they yield.
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w(zpx(STRIP_MIN))
                                .flex()
                                .items_center()
                                .gap(zpx(4.0))
                                .child(measure_room)
                                .child(
                                    div()
                                        .relative()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("tab-strip:{pane}")))
                                                .min_w_0()
                                                .flex()
                                                .items_center()
                                                .gap(zpx(4.0))
                                                .overflow_x_scroll()
                                                .track_scroll(&scroll)
                                                // A wheel takes over from a glide.
                                                .on_scroll(cx.listener({
                                                    let at = (workstream.to_string(), pane);
                                                    move |this, _, _, _| {
                                                        if let Some(s) =
                                                            this.tab_scroll.get_mut(&at)
                                                        {
                                                            s.glide = None;
                                                        }
                                                    }
                                                }))
                                                .children(strip),
                                        )
                                        .child(settle)
                                        .children(chevrons),
                                )
                                .child(new_tab)
                                .child(preview),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(zpx(4.0))
                                .children(crate::features::session_extras::badges::badges(
                                    self, workstream, pane, cx,
                                ))
                                .child(split)
                                .children(close_pane),
                        ),
                )
                .child(body),
        )
        .into_any_element()
    }
}
