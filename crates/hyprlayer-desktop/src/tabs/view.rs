//! The pane grid: each leaf is a tab strip over the active tab's view.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use hyprlayer_core::settings::Engine;
use hyprlayer_models::{PtyAgent, PtyAgentState, SessionState, Stage};
use hyprlayer_ui::icon::{dot, icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::features::session::composer;
use crate::features::terminal::{self as terminal, TERMINAL};
use crate::features::{goals, plan, web};
use crate::navigation::Navigation;
use crate::tabs::seed;
use crate::tabs::tree::{Dir, Layout, Tab, SESSION};

/// A dot's tone, named for the paint. `Working` is `--color-working` (`--color-research`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Working,
    Ok,
    Warn,
    Bad,
    Idle,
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

    /// `toAgentState`; `last_reply` stands in for Tauri's sticky `started`.
    fn of_pty(agent: &PtyAgent) -> Self {
        match agent.state {
            PtyAgentState::Working => Self::Working,
            PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => Self::Warn,
            PtyAgentState::Idle if agent.last_reply.is_some() => Self::Ok,
            _ => Self::Idle,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Bad => "bad",
            Self::Idle => "idle",
        }
    }

    fn color(self, t: &Tokens) -> Hsla {
        match self {
            Self::Working => t.stages.research,
            Self::Ok => t.ok,
            Self::Warn => t.warn,
            Self::Bad => t.bad,
            Self::Idle => t.ink_dim.opacity(0.5),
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
            .child(dot(zpx(6.0), tone.color(t), pulse)),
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
        TERMINAL if terminal::is_agent_tab(&tab.spec) => {
            let tone =
                (nav.tab_pty_agent(workstream, tab, cx)).map_or(Tone::Idle, |a| Tone::of_pty(&a));
            Some((tone, tone == Tone::Working))
        }
        _ => None,
    }
}

/// `EngineGlyph`: the engine's character in its `accentToken`'s colour; its id names the engine.
fn engine_glyph(engine: &Engine, tab: u32, t: &Tokens) -> AnyElement {
    let color = match engine.accent_token.as_str() {
        "--color-validate" => t.stages.validate,
        "--color-brand" => t.brand,
        "--color-commit" => t.commit,
        _ => t.accent,
    };
    tracked(
        format!("tab-engine:{tab}:{}", engine.id),
        div()
            .relative()
            .flex_none()
            .typed(Type::UiSm)
            .text_color(color)
            .child(SharedString::from(engine.glyph.clone())),
    )
    .into_any_element()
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
        // Tauri wraps every viewer's icon in `text-ink-dim`; only the label takes the pill's ink.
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
                let (bg, ink) = composer::mode_tone(stage, &t);
                tracked(
                    format!("tab-mode:{}:{}", tab.id, stage.as_str()),
                    div()
                        .relative()
                        .flex_none()
                        .p(zpx(2.0))
                        .rounded(zpx(4.0))
                        .bg(bg)
                        .text_color(ink)
                        .child(icon(composer::mode_icon(stage), Size::Md)),
                )
                .into_any_element()
            }
            TERMINAL => {
                match terminal::glyph_engine(spec, self.tab_pty_agent(workstream, tab, cx).as_ref())
                {
                    Some(id) => {
                        let engine = terminal::engine(&id, self.settings.read(cx).last());
                        engine_glyph(&engine, tab.id, &t)
                    }
                    None => plain(Key::Terminal),
                }
            }
            plan::KIND => plain(Key::Doc),
            goals::KIND => plain(Key::Goal),
            web::KIND => plain(Key::Globe),
            _ => plain(Key::Doc),
        }
    }

    /// The pane's "Split pane" menu.
    fn split_menu(&mut self, workstream: &str, pane: u32, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let nav = cx.entity();
        let ws = workstream.to_string();
        let multi = self.tabs(workstream).layout.leaves().len() > 1;
        let id = format!("tab-split:{pane}");
        let button = Button::new(SharedString::from(id.clone()))
            .ghost()
            .size(zpx(32.0))
            .rounded(gpui::px(3.0))
            .text_color(t.ink_dim)
            .child(icon(Key::Split, Size::Md))
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                let split = |dir: Dir| {
                    let (nav, ws) = (nav.clone(), ws.clone());
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        nav.update(cx, |n, cx| {
                            n.tabs(&ws).focus_pane(pane);
                            n.on_split(dir, cx)
                        })
                    }
                };
                let merge = {
                    let (nav, ws) = (nav.clone(), ws.clone());
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        nav.update(cx, |n, cx| {
                            n.tabs(&ws).focus_pane(pane);
                            n.tab_command(cx, |t| t.merge_pane(pane))
                        })
                    }
                };
                menu.item(
                    PopupMenuItem::new("Split right")
                        .icon(icon(Key::Split, Size::Sm))
                        .on_click(split(Dir::Row)),
                )
                .item(
                    PopupMenuItem::new("Split down")
                        .icon(icon(Key::SplitDown, Size::Sm))
                        .on_click(split(Dir::Col)),
                )
                .item(PopupMenuItem::separator())
                .item(
                    PopupMenuItem::new("Close pane (keep tabs)")
                        .icon(icon(Key::Close, Size::Sm))
                        .disabled(!multi)
                        .on_click(merge),
                )
            });
        tracked(id, div().relative().child(button)).into_any_element()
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
        let layout = self.tabs(workstream).layout.clone();
        self.render_layout(workstream, &layout, window, cx)
    }

    fn render_layout(
        &mut self,
        workstream: &str,
        layout: &Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match layout {
            Layout::Leaf(pane) => self.render_pane(workstream, *pane, window, cx),
            Layout::Split { dir, ratio, a, b } => {
                let edge = tokens(cx).edge;
                let a = self.render_layout(workstream, a, window, cx);
                let b = self.render_layout(workstream, b, window, cx);
                let side = |el: AnyElement, share: f32| {
                    div()
                        .flex_basis(zpx(0.0))
                        .flex_grow(share)
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .child(el)
                };
                let split = div().size_full().flex();
                match dir {
                    Dir::Row => split
                        .flex_row()
                        .child(side(a, *ratio))
                        .child(div().w(zpx(1.0)).bg(edge))
                        .child(side(b, 1.0 - ratio)),
                    Dir::Col => split
                        .flex_col()
                        .child(side(a, *ratio))
                        .child(div().h(zpx(1.0)).bg(edge))
                        .child(side(b, 1.0 - ratio)),
                }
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
        let active = tabs.active.get(&pane).copied();
        let tab = tabs.tabs.iter().find(|tab| Some(tab.id) == active).cloned();
        let body = tab
            .as_ref()
            .map(|tab| self.tab_view(workstream, tab, window, cx));
        if tabs.focused == pane {
            self.follow_focus(workstream, tab.as_ref(), body.as_ref(), window, cx);
        }
        let closable = tabs.layout.leaves().len() > 1 || tabs.in_pane(pane).len() > 1;
        // `ScrollableTabStrip` brings the active tab into view when it changes.
        let scroll = {
            let scroller = self
                .tab_scroll
                .entry((workstream.to_string(), pane))
                .or_default();
            if scroller.shown != active {
                scroller.shown = active;
                if let Some(at) = tabs.in_pane(pane).iter().position(|t| Some(t.id) == active) {
                    scroller.handle.scroll_to_item(at);
                }
            }
            scroller.handle.clone()
        };
        let overflow = |handle: &gpui::ScrollHandle| {
            let (at, span) = (handle.offset().x, handle.max_offset().x);
            (f32::from(at) < -1.0, f32::from(span + at) > 1.0)
        };
        // Read before the strip lays out, so it is the last frame's.
        let edges = overflow(&scroll);
        let first = tabs.layout.leaves().first() == Some(&pane);
        let strip: Vec<_> = tabs
            .in_pane(pane)
            .into_iter()
            .map(|tab| {
                let (id, ws) = (tab.id, workstream.to_string());
                let nudge = tab.spec.kind == SESSION;
                let dot = (tab_dot_paint(self, workstream, tab, cx))
                    .map(|paint| tab_dot(paint, pane, id, nudge, &t));
                let key = format!("tab:{pane}:{id}");
                let selected = active == Some(id);
                let group = SharedString::from(key.clone());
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
                    div()
                        .id(SharedString::from(key.clone()))
                        .group(SharedString::from(key))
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
                        .child(self.tab_icon(workstream, tab, cx))
                        .child(
                            div()
                                .max_w(zpx(160.0))
                                .truncate()
                                .child(tab.spec.title.clone()),
                        )
                        .children(dot)
                        .children(close),
                )
            })
            .collect();
        let add_ws = workstream.to_string();
        let new_tab = tracked(
            format!("tab-new:{pane}"),
            strip_button(format!("tab-new:{pane}"), t)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let engine = this.new_tab_engine(cx);
                    let tabs = this.tabs(&add_ws);
                    if !tabs.focus_pane(pane) {
                        return;
                    }
                    let title = tabs.new_agent_title();
                    tabs.append(seed::agent(engine.as_deref(), title));
                    this.save();
                    cx.notify();
                }))
                .child(icon(Key::Add, Size::Md)),
        );
        let web_ws = workstream.to_string();
        let preview = tracked(
            format!("tab-preview:{pane}"),
            strip_button(format!("tab-preview:{pane}"), t)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.open_web_preview(&web_ws, pane, cx)),
                )
                .child(icon(Key::Globe, Size::Md)),
        );
        // `ScrollableTabStrip`'s chevrons, over each overflowing edge. `max_offset` is last
        // paint's, so this measures again after the strip lays out and repaints on a change.
        let settle = {
            let handle = scroll.clone();
            gpui::canvas(
                move |_, _, cx: &mut App| {
                    if overflow(&handle) != edges {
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
                let handle = scroll.clone();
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
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            let step = f32::from(handle.bounds().size.width) * 0.7;
                            let span = f32::from(handle.max_offset().x);
                            let at = f32::from(handle.offset().x);
                            let x = at + if back { step } else { -step };
                            let y = handle.offset().y;
                            handle.set_offset(gpui::point(gpui::px(x.clamp(-span, 0.0)), y));
                            cx.notify();
                        }))
                        .child(icon(key, Size::Md)),
                )
                .into_any_element()
            })
            .collect();
        let split = self.split_menu(workstream, pane, cx);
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
        tracked(
            format!("pane:{pane}"),
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .min_w_0()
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
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(zpx(4.0))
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
                                .flex_none()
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
                .child(div().flex_1().min_h_0().children(body)),
        )
        .into_any_element()
    }
}
