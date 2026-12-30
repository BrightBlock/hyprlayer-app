use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AnyView, App, Bounds, Context, Corners, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window, canvas, div, fill,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_models::HostStats;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::meter::{
    Fill, Palette, device_edges, device_per_css, logical_rect, meter, slot_spans, tone,
};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{anchor, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::{Tone, age};
use crate::connection::Status;
use crate::features::hosts::Hosts;
use crate::features::lead::meters::{format_percent, percent_of};
use crate::navigation::Navigation;
use crate::services::Services;

pub const SPARK_SLOTS: usize = 6;
pub const SWAP_SHOWN_FROM: f32 = 10.0;
pub const SWAP_HIDE_BELOW: f32 = 5.0;
pub const SWAP_HIDE_AFTER: Duration = Duration::from_secs(60);
const GRAPH_W: f32 = 35.0;
const GRAPH_H: f32 = 12.0;
const MIN_BAR_PCT: f32 = 7.0;
const MENU_WIDTH: f32 = 306.0;
const MENU_WIDTH_STATS: f32 = 360.0;

#[derive(Clone, Debug, PartialEq)]
pub enum CpuReading {
    Percent { percent: f32, recent: Vec<f32> },
    Load { per_core: Option<f64> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerStatsView {
    pub cpu: CpuReading,
    pub memory: Option<f32>,
    pub swap: Option<f32>,
    pub agents: Option<usize>,
    pub workstreams: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SwapVisibility {
    #[default]
    Hidden,
    Shown {
        low_since: Option<Instant>,
    },
}

impl SwapVisibility {
    fn update(&mut self, percent: Option<f32>, now: Instant) -> bool {
        let Some(pct) = percent else {
            *self = Self::Hidden;
            return false;
        };
        match self {
            Self::Hidden => {
                if pct >= SWAP_SHOWN_FROM {
                    *self = Self::Shown { low_since: None };
                    true
                } else {
                    false
                }
            }
            Self::Shown { low_since } => {
                if pct < SWAP_HIDE_BELOW {
                    let since = *low_since.get_or_insert(now);
                    if now.duration_since(since) >= SWAP_HIDE_AFTER {
                        *self = Self::Hidden;
                        false
                    } else {
                        true
                    }
                } else {
                    *low_since = None;
                    true
                }
            }
        }
    }

    fn is_shown(self) -> bool {
        matches!(self, Self::Shown { .. })
    }
}

fn raw_swap_percent(stats: &HostStats) -> Option<f32> {
    (stats.swap_total > 0.0).then(|| percent_of(stats.swap_used, stats.swap_total))
}

pub fn server_stats_view(
    stats: Option<&HostStats>,
    agents: Option<usize>,
    workstreams: Option<usize>,
    show_swap: bool,
) -> Option<ServerStatsView> {
    let stats = stats?;
    let cpu = match (&stats.cpu_history, stats.cpu_percent) {
        (Some(history), Some(percent)) => {
            let recent = match history.as_slice() {
                [] => vec![percent],
                samples => samples[samples.len().saturating_sub(SPARK_SLOTS)..].to_vec(),
            };
            CpuReading::Percent { percent, recent }
        }
        (Some(_), None) => return None,
        (None, _) => {
            let per_core = stats.load.map(|l| l[0] / f64::from(stats.cpus.max(1)));
            if per_core.is_none() && stats.memory_total <= 0.0 {
                return None;
            }
            CpuReading::Load { per_core }
        }
    };
    let memory =
        (stats.memory_total > 0.0).then(|| percent_of(stats.memory_used, stats.memory_total));
    let swap = show_swap.then(|| raw_swap_percent(stats)).flatten();
    Some(ServerStatsView {
        cpu,
        memory,
        swap,
        agents,
        workstreams,
    })
}

fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("{n} {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

fn status_tooltip(
    full: String,
    head: String,
    metrics: Option<String>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let full = SharedString::from(full);
    let head = SharedString::from(head);
    let metrics = metrics.map(SharedString::from);
    move |window, cx| {
        let (full, head, metrics) = (full.clone(), head.clone(), metrics.clone());
        Tooltip::element(move |_, _| {
            tracked_with(
                || format!("tooltip:{full}"),
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .child(head.clone())
                    .children(metrics.clone()),
            )
        })
        .build(window, cx)
    }
}

fn tooltip_lines(base: &str, view: Option<&ServerStatsView>) -> (String, Option<String>) {
    let Some(view) = view else {
        return (base.to_string(), None);
    };
    let mut top = vec![base.to_string()];
    if let Some(agents) = view.agents {
        top.push(format!("{} running", plural(agents, "agent")));
    }
    if let Some(workstreams) = view.workstreams {
        top.push(plural(workstreams, "workstream"));
    }
    let mut stats = Vec::new();
    match &view.cpu {
        CpuReading::Percent { percent, .. } => {
            stats.push(format!("CPU {}", format_percent(*percent)));
        }
        CpuReading::Load {
            per_core: Some(load),
        } => stats.push(format!("load {load:.2}/core")),
        CpuReading::Load { per_core: None } => {}
    }
    if let Some(mem) = view.memory {
        stats.push(format!("Memory {}", format_percent(mem)));
    }
    if let Some(swap) = view.swap {
        stats.push(format!("Swap {}", format_percent(swap)));
    }
    let second = (!stats.is_empty()).then(|| stats.join(" · "));
    (top.join(" · "), second)
}

pub fn server_stats_summary(view: &ServerStatsView) -> String {
    let mut parts = Vec::new();
    match &view.cpu {
        CpuReading::Percent { percent, .. } => {
            parts.push(format!("CPU {}", format_percent(*percent)))
        }
        CpuReading::Load {
            per_core: Some(load),
        } => parts.push(format!("load {load:.2}/core")),
        CpuReading::Load { per_core: None } => {}
    }
    if let Some(mem) = view.memory {
        parts.push(format!("Memory {}", format_percent(mem)));
    }
    if let Some(swap) = view.swap {
        parts.push(format!("Swap {}", format_percent(swap)));
    }
    if let Some(agents) = view.agents {
        parts.push(format!("{} running", plural(agents, "agent")));
    }
    if let Some(workstreams) = view.workstreams {
        parts.push(plural(workstreams, "workstream"));
    }
    parts.join(" · ")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerStatusProps {
    pub show_label: bool,
    pub show_counts: bool,
    pub stats_enabled: bool,
    pub status_open: bool,
    pub practice: bool,
    pub lost_at: Option<Instant>,
}

pub struct ServerStatus {
    nav: WeakEntity<Navigation>,
    services: Services,
    hosts: Entity<Hosts>,
    props: ServerStatusProps,
    swap_visibility: SwapVisibility,
    swap_generation: Option<u64>,
    last_agents: Option<usize>,
    last_workstreams: Option<usize>,
    renders: u64,
    _subscriptions: Vec<Subscription>,
}

impl ServerStatus {
    pub fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        hosts: Entity<Hosts>,
        cx: &mut Context<Self>,
    ) -> Self {
        let host_sub = cx.observe(&services.host_stats, |this, _, cx| {
            this.sync_swap_visibility(cx);
            if this.props.stats_enabled && !this.props.practice {
                cx.notify();
            }
        });
        let sessions_sub = cx.observe(&services.sessions, |this, sessions, cx| {
            let count = sessions.read(cx).current(cx).map(Vec::len);
            if count != this.last_agents {
                this.last_agents = count;
                if this.props.stats_enabled && !this.props.practice {
                    cx.notify();
                }
            }
        });
        let ws_sub = cx.observe(&services.workstreams, |this, workstreams, cx| {
            let count = workstreams.read(cx).current(cx).map(Vec::len);
            if count != this.last_workstreams {
                this.last_workstreams = count;
                if this.props.stats_enabled && !this.props.practice {
                    cx.notify();
                }
            }
        });
        let hosts_sub = cx.observe(&hosts, |this, _, cx| {
            this.sync_swap_visibility(cx);
            cx.notify();
        });
        let conn_sub = cx.observe(&services.connection, |this, _, cx| {
            this.sync_swap_visibility(cx);
            cx.notify();
        });
        Self {
            nav,
            services,
            hosts,
            props: ServerStatusProps::default(),
            swap_visibility: SwapVisibility::Hidden,
            swap_generation: None,
            last_agents: None,
            last_workstreams: None,
            renders: 0,
            _subscriptions: vec![host_sub, sessions_sub, ws_sub, hosts_sub, conn_sub],
        }
    }

    pub fn sync(&mut self, props: ServerStatusProps, cx: &mut Context<Self>) {
        if self.props != props {
            self.props = props;
            self.sync_swap_visibility(cx);
            cx.notify();
        }
    }

    fn sync_swap_visibility(&mut self, cx: &App) {
        let generation = self.services.connection.read(cx).live_generation();
        if generation != self.swap_generation {
            self.swap_generation = generation;
            self.swap_visibility = SwapVisibility::Hidden;
        }
        if !self.props.stats_enabled || self.props.practice || !self.connected_and_idle(cx) {
            self.swap_visibility = SwapVisibility::Hidden;
            return;
        }
        let stats = self.services.host_stats.read(cx).current(cx);
        let pct = stats.as_ref().and_then(raw_swap_percent);
        let now = cx.background_executor().now();
        self.swap_visibility.update(pct, now);
    }

    pub fn renders(&self) -> u64 {
        self.renders
    }

    fn connected_and_idle(&self, cx: &App) -> bool {
        let updating = self.hosts.read(cx).updating;
        !updating
            && matches!(
                self.services.connection.read(cx).status(),
                Status::Connected { .. }
            )
    }

    fn current_view(&self, cx: &App) -> Option<ServerStatsView> {
        if !self.props.stats_enabled || self.props.practice || !self.connected_and_idle(cx) {
            return None;
        }
        let stats = self.services.host_stats.read(cx).current(cx);
        let agents = self.services.sessions.read(cx).current(cx).map(Vec::len);
        let workstreams = self.services.workstreams.read(cx).current(cx).map(Vec::len);
        server_stats_view(
            stats.as_ref(),
            agents,
            workstreams,
            self.swap_visibility.is_shown(),
        )
    }

    fn label_and_tone(&self, cx: &App) -> (String, Tone, String) {
        let c = self.services.connection.read(cx);
        if self.hosts.read(cx).updating {
            return ("updating".into(), Tone::Warn, "Updating server".into());
        }
        match c.status() {
            Status::Connected { outdated } => {
                let named = self.hosts.read(cx).link(cx).and_then(|l| l.name());
                let label = named
                    .as_deref()
                    .map_or("connected".into(), |n| format!("connected · {n}"));
                let title = named
                    .as_deref()
                    .map_or("Connected to this machine".into(), |n| {
                        format!("Connected to {n}")
                    });
                let tone = if *outdated { Tone::Warn } else { Tone::Ok };
                (label, tone, title)
            }
            Status::Connecting => (
                "connecting".into(),
                Tone::Warn,
                "Connecting to server".into(),
            ),
            Status::Lost { .. } if c.attempting() && c.halted().is_none() => (
                "retrying".into(),
                Tone::Warn,
                "Reconnecting to server".into(),
            ),
            Status::Lost { .. } => {
                let secs = self
                    .props
                    .lost_at
                    .map(|at| at.elapsed().as_secs())
                    .unwrap_or_default();
                (
                    format!("offline · {}", age(secs)),
                    Tone::Warn,
                    "Server offline".into(),
                )
            }
            Status::Blocked { .. } => ("offline".into(), Tone::Bad, "Server offline".into()),
        }
    }

    fn tooltip_text(&self, view: Option<&ServerStatsView>, base: &str) -> String {
        match view.map(server_stats_summary).filter(|s| !s.is_empty()) {
            Some(summary) => format!("{base} · {summary}"),
            None => base.to_string(),
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        let feed = self.services.host_stats.read(cx);
        let view = self.current_view(cx);
        let (_, _, base) = self.label_and_tone(cx);
        let tooltip = self.tooltip_text(view.as_ref(), &base);
        let counts_shown = view.as_ref().is_some_and(|v| {
            self.props.show_counts && (v.agents.is_some() || v.workstreams.is_some())
        });
        json!({
            "enabled": self.props.stats_enabled,
            "polling": feed.polling(),
            "fetches": feed.fetches(cx),
            "renders": self.renders,
            "shown": view.is_some(),
            "countsShown": counts_shown,
            "swapShown": view.as_ref().is_some_and(|v| v.swap.is_some()),
            "tooltip": tooltip,
            "agents": view.as_ref().and_then(|v| v.agents),
            "workstreams": view.as_ref().and_then(|v| v.workstreams),
        })
    }
}

impl Render for ServerStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let t = tokens(cx);
        let (label, tone, base_title) = self.label_and_tone(cx);
        let updating = self.hosts.read(cx).updating;
        let view = self.current_view(cx);
        let (head, metrics) = tooltip_lines(&base_title, view.as_ref());
        let tooltip = self.tooltip_text(view.as_ref(), &base_title);
        let nav = self.nav.clone();
        let show_label = self.props.show_label;
        let show_counts = self.props.show_counts;
        let status_open = self.props.status_open;
        let readout = view.map(|v| render_readout(&v, show_counts, cx));
        let button = div()
            .id("status")
            .relative()
            .h(zpx(24.0))
            .px(zpx(6.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(6.0))
            .rounded(zpx(3.0))
            .cursor_pointer()
            .text_color(t.ink_dim)
            .when(status_open, |el| el.bg(t.panel_2).text_color(t.ink))
            .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
            .when(!status_open, |el| {
                el.tooltip(status_tooltip(tooltip, head, metrics))
            })
            .on_click(move |_, _, cx| {
                let _ = nav.update(cx, |this, cx| {
                    if this.connection.read(cx).client().is_none() {
                        this.hosts.update(cx, |h, cx| h.show_dialog(cx));
                        this.status_open = false;
                    } else {
                        this.status_open = !this.status_open;
                        if this.status_open {
                            this.hosts.update(cx, |h, cx| h.reload(cx));
                        }
                    }
                    crate::features::session_extras::sessions::close(cx);
                    cx.notify();
                });
            })
            .map(|el| {
                if updating {
                    el.child(hyprlayer_ui::icon::spinner(Size::Xs, t.ink_dim))
                } else {
                    el.child(
                        div()
                            .flex_none()
                            .text_color(match tone {
                                Tone::Ok => t.ink_dim,
                                Tone::Warn => t.warn,
                                Tone::Bad => t.bad_ink,
                            })
                            .child(icon(Key::Server, Size::Xs)),
                    )
                }
            })
            .when(show_label, |el| {
                el.child(div().whitespace_nowrap().child(label))
            })
            .child(
                div()
                    .size(zpx(6.0))
                    .flex_none()
                    .rounded_full()
                    .bg(tone.color(t)),
            )
            .children(readout);
        tracked("status", anchor("status", button, cx))
    }
}

fn rule(t: Tokens) -> gpui::Div {
    div().w(zpx(1.0)).h(zpx(12.0)).flex_none().bg(t.edge)
}

fn part(key: Key, child: impl IntoElement, t: Tokens) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(5.0))
        .child(
            div()
                .flex_none()
                .text_color(t.ink_dim)
                .child(icon(key, Size::Xs)),
        )
        .child(child)
}

fn cpu_spark(recent: Vec<f32>, p: Palette) -> impl IntoElement {
    tracked(
        "stats-cpu",
        div()
            .relative()
            .w(zpx(GRAPH_W))
            .h(zpx(GRAPH_H))
            .flex_none()
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                        let scale = window.scale_factor();
                        let per_css = device_per_css(window);
                        let gap = per_css.round().max(1.0) as i32;
                        let (x0, y0, x1, y1) = device_edges(bounds, scale);
                        let spans = slot_spans(x1 - x0, SPARK_SLOTS, gap);
                        let empty = SPARK_SLOTS.saturating_sub(recent.len());
                        let min_h = per_css.round().max(1.0) as i32;
                        let radius = zpx(1.0).to_pixels(window.rem_size());
                        let top = Corners {
                            top_left: radius,
                            top_right: radius,
                            ..Default::default()
                        };
                        for (&(from, to), &v) in spans[empty..].iter().zip(&recent) {
                            let height =
                                (((y1 - y0) as f32) * (v.max(MIN_BAR_PCT) / 100.0)).round() as i32;
                            let bar =
                                logical_rect(scale, x0 + from, y1 - height.max(min_h), x0 + to, y1);
                            window.paint_quad(fill(bar, p.fill(tone(v))).corner_radii(top));
                        }
                    },
                )
                .size_full(),
            ),
    )
}

fn stat_meter(id: &'static str, percent: f32, p: Palette) -> AnyElement {
    tracked(
        id,
        div()
            .relative()
            .w(zpx(GRAPH_W))
            .h(zpx(GRAPH_H))
            .flex_none()
            .child(meter(percent, None, Fill::Gradient, p).size_full()),
    )
    .into_any_element()
}

fn count_item(id: &'static str, key: Key, value: usize, t: Tokens) -> AnyElement {
    tracked(
        id,
        div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(5.0))
            .child(
                div()
                    .flex_none()
                    .text_color(t.ink_dim)
                    .child(icon(key, Size::Xs)),
            )
            .child(
                div()
                    .typed(Type::Meta)
                    .tabular()
                    .text_color(t.ink_2)
                    .child(value.to_string()),
            ),
    )
    .into_any_element()
}

fn render_readout(view: &ServerStatsView, show_counts: bool, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let p = Palette::current(cx);
    let cpu = match &view.cpu {
        CpuReading::Percent { recent, .. } => part(Key::Cpu, cpu_spark(recent.clone(), p), t),
        CpuReading::Load { per_core } => part(
            Key::Load,
            tracked(
                "stats-load",
                div()
                    .relative()
                    .typed(Type::Meta)
                    .tabular()
                    .text_color(t.ink_2)
                    .child(per_core.map_or_else(|| "–".into(), |v| format!("{v:.2}"))),
            ),
            t,
        ),
    };
    let counts = show_counts && (view.agents.is_some() || view.workstreams.is_some());
    tracked(
        "status-stats",
        div()
            .relative()
            .ml(zpx(4.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(10.0))
            .child(rule(t))
            .child(cpu)
            .children(
                view.memory
                    .map(|pct| part(Key::Memory, stat_meter("stats-memory", pct, p), t)),
            )
            .children(
                view.swap
                    .map(|pct| part(Key::Swap, stat_meter("stats-swap", pct, p), t)),
            )
            .when(counts, |el| {
                el.child(rule(t))
                    .children(
                        view.agents
                            .map(|n| count_item("stats-agents", Key::Agents, n, t)),
                    )
                    .children(
                        view.workstreams
                            .map(|n| count_item("stats-workstreams", Key::Branch, n, t)),
                    )
            }),
    )
    .into_any_element()
}

pub struct ServerPopover {
    nav: WeakEntity<Navigation>,
    services: Services,
    hosts: Entity<Hosts>,
    stats_shown: bool,
    _subscriptions: Vec<Subscription>,
}

impl ServerPopover {
    pub fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        hosts: Entity<Hosts>,
        cx: &mut Context<Self>,
    ) -> Self {
        let host_sub = cx.observe(&services.host_stats, |this, _, cx| {
            if this.stats_shown {
                cx.notify();
            }
        });
        let sessions_sub = cx.observe(&services.sessions, |this, _, cx| {
            if this.stats_shown {
                cx.notify();
            }
        });
        let ws_sub = cx.observe(&services.workstreams, |_, _, cx| cx.notify());
        let hosts_sub = cx.observe(&hosts, |_, _, cx| cx.notify());
        Self {
            nav,
            services,
            hosts,
            stats_shown: false,
            _subscriptions: vec![host_sub, sessions_sub, ws_sub, hosts_sub],
        }
    }

    pub fn sync(&mut self, stats_shown: bool, cx: &mut Context<Self>) {
        if self.stats_shown != stats_shown {
            self.stats_shown = stats_shown;
            cx.notify();
        }
    }
}

impl Render for ServerPopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let worktrees = Navigation::worktree_count(&self.services.workstreams, cx);
        let host_stats = self
            .stats_shown
            .then(|| crate::features::hosts::menu::MenuHostStats {
                stats: self.services.host_stats.read(cx).current(cx),
                agents: self.services.sessions.read(cx).current(cx).map(Vec::len),
                workstreams: self.services.workstreams.read(cx).current(cx).map(Vec::len),
            });
        let nav = self.nav.clone();
        let menu = crate::features::hosts::menu::render(
            &self.hosts,
            worktrees,
            host_stats.as_ref(),
            move |cx| {
                let _ = nav.update(cx, |n, cx| {
                    n.status_open = false;
                    n.open_settings(crate::features::settings::Section::Servers, None, cx);
                });
            },
            cx,
        );
        let width = if self.stats_shown {
            MENU_WIDTH_STATS
        } else {
            MENU_WIDTH
        };
        let max_h = (window.viewport_size().height - zpx(84.0).to_pixels(window.rem_size()))
            .max(zpx(160.0).to_pixels(window.rem_size()));
        tracked(
            "status-popover",
            div()
                .relative()
                .occlude()
                .w(zpx(width))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow_md()
                .typed(Type::Ui)
                .text_color(t.ink)
                .child(
                    div()
                        .id("status-popover-scroll")
                        .max_h(max_h)
                        .overflow_y_scroll()
                        .p(zpx(6.0))
                        .flex()
                        .flex_col()
                        .gap(zpx(6.0))
                        .child(menu),
                ),
        )
    }
}
