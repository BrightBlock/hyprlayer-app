use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Bounds, Context, Corners, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, canvas, div,
    fill,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_models::{HostStats, LeadView};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::meter::{
    Fill, Palette, device_edges, device_per_css, logical_rect, meter, slot_spans, tone,
};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{anchor, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::{Tone, age, measure_text};
use crate::connection::Status;
use crate::features::dashboard;
use crate::features::hosts::Hosts;
use crate::features::lead::meters::{format_percent, percent_of};
use crate::navigation::Navigation;
use crate::query::Query;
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
const SERVER_BASE_W: f32 = 36.0;
const READOUT_LEAD_W: f32 = 11.0;
const GRAPH_PART_W: f32 = 10.0 + 12.0 + 5.0 + GRAPH_W;
const LABEL_GAP_W: f32 = 6.0;
const TOOLTIP_STATS_MIN_W: f32 = 240.0;
const MIN_SERVER_NAME_CHARS: usize = 6;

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

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum LabelPlan {
    #[default]
    Hidden,
    StatusOnly,
    Full,
    Truncated(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ServerBarPlan {
    label: LabelPlan,
    show_stats: bool,
    show_memory: bool,
    show_swap: bool,
    show_counts: bool,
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

fn workstream_count(
    workstreams: &Entity<Query<(), Vec<WorkstreamView>>>,
    leads: &Entity<Query<(), Vec<LeadView>>>,
    cx: &App,
) -> Option<usize> {
    let views = workstreams.read(cx).current(cx)?;
    let lead_list = leads.read(cx).current(cx).map_or(&[][..], Vec::as_slice);
    Some(
        views
            .iter()
            .filter(|w| {
                !w.item.lead
                    && !lead_list
                        .iter()
                        .any(|l| l.workstream_id.as_deref() == Some(w.item.id.as_str()))
            })
            .count(),
    )
}

fn live_counts_in(
    nav: &Navigation,
    workstreams: &Entity<Query<(), Vec<WorkstreamView>>>,
    leads: &Entity<Query<(), Vec<LeadView>>>,
    cx: &App,
) -> (Option<usize>, Option<usize>) {
    let agents = dashboard::running_agents(nav, cx);
    let ws = workstream_count(workstreams, leads, cx);
    (agents, ws)
}

fn live_counts(
    nav: &WeakEntity<Navigation>,
    workstreams: &Entity<Query<(), Vec<WorkstreamView>>>,
    leads: &Entity<Query<(), Vec<LeadView>>>,
    cx: &App,
) -> (Option<usize>, Option<usize>) {
    match nav.upgrade() {
        Some(n) => live_counts_in(n.read(cx), workstreams, leads, cx),
        None => (None, workstream_count(workstreams, leads, cx)),
    }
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

struct ServerTooltip {
    tooltip: Entity<Tooltip>,
    _observe: Option<Subscription>,
}

impl ServerTooltip {
    fn new(status: WeakEntity<ServerStatus>, cx: &mut Context<Self>) -> Self {
        let weak = status.clone();
        let tooltip = cx.new(|_| {
            Tooltip::element(move |_, cx| {
                let Some(entity) = weak.upgrade() else {
                    return div().into_any_element();
                };
                let (full, head, metrics) = entity.read(cx).tooltip_parts(cx);
                let has_metrics = metrics.is_some();
                let full = SharedString::from(full);
                let head = SharedString::from(head);
                let metrics = metrics.map(SharedString::from);
                tracked_with(
                    || format!("tooltip:{full}"),
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .gap(zpx(2.0))
                        .tabular()
                        .when(has_metrics, |el| el.min_w(zpx(TOOLTIP_STATS_MIN_W)))
                        .child(head)
                        .children(metrics),
                )
                .into_any_element()
            })
        });
        let target = tooltip.downgrade();
        let observe = status.upgrade().map(|entity| {
            cx.observe(&entity, move |_, _, cx| {
                let _ = target.update(cx, |_, cx| cx.notify());
                cx.notify();
            })
        });
        Self {
            tooltip,
            _observe: observe,
        }
    }
}

impl Render for ServerTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.tooltip.clone()
    }
}

fn status_tooltip(
    status: WeakEntity<ServerStatus>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| {
        let status = status.clone();
        cx.new(|cx| ServerTooltip::new(status, cx)).into()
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

fn fit_label(full: f32, min_w: f32, hard: f32, soft: f32) -> LabelPlan {
    if full <= soft {
        LabelPlan::Full
    } else {
        let chosen = soft.clamp(min_w, hard).floor().max(min_w);
        if chosen < full {
            LabelPlan::Truncated(chosen)
        } else {
            LabelPlan::Full
        }
    }
}

fn min_named_sample(base: &str, name: &str) -> String {
    if name.chars().count() <= MIN_SERVER_NAME_CHARS {
        format!("{base} · {name}")
    } else {
        let prefix: String = name.chars().take(MIN_SERVER_NAME_CHARS).collect();
        format!("{base} · {prefix}…")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerStatusProps {
    pub show_label: bool,
    pub compact: bool,
    pub stats_enabled: bool,
    pub status_open: bool,
    pub practice: bool,
    pub lost_at: Option<Instant>,
    pub tab_activity_rev: u64,
    pub budget_hard: u32,
    pub budget_soft: u32,
}

pub struct ServerStatus {
    nav: WeakEntity<Navigation>,
    services: Services,
    hosts: Entity<Hosts>,
    leads: Entity<Query<(), Vec<LeadView>>>,
    props: ServerStatusProps,
    swap_visibility: SwapVisibility,
    swap_generation: Option<u64>,
    last_agents: Option<usize>,
    last_workstreams: Option<usize>,
    last_plan: ServerBarPlan,
    renders: u64,
    _subscriptions: Vec<Subscription>,
}

impl ServerStatus {
    pub fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        hosts: Entity<Hosts>,
        leads: Entity<Query<(), Vec<LeadView>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let host_sub = cx.observe(&services.host_stats, |this, _, cx| {
            this.sync_swap_visibility(cx);
            if this.props.stats_enabled && !this.props.practice {
                cx.notify();
            }
        });
        let sessions_sub = cx.observe(&services.sessions, |this, _, cx| {
            this.sync_counts(cx);
        });
        let ptys_sub = cx.observe(&services.ptys, |this, _, cx| {
            this.sync_counts(cx);
        });
        let ws_sub = cx.observe(&services.workstreams, |this, _, cx| {
            this.sync_counts(cx);
        });
        let leads_sub = cx.observe(&leads, |this, _, cx| {
            this.sync_counts(cx);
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
            leads,
            props: ServerStatusProps::default(),
            swap_visibility: SwapVisibility::Hidden,
            swap_generation: None,
            last_agents: None,
            last_workstreams: None,
            last_plan: ServerBarPlan::default(),
            renders: 0,
            _subscriptions: vec![
                host_sub,
                sessions_sub,
                ptys_sub,
                ws_sub,
                leads_sub,
                hosts_sub,
                conn_sub,
            ],
        }
    }

    fn sync_counts(&mut self, cx: &mut Context<Self>) {
        if !self.props.stats_enabled || self.props.practice {
            return;
        }
        let (agents, workstreams) =
            live_counts(&self.nav, &self.services.workstreams, &self.leads, cx);
        if agents != self.last_agents || workstreams != self.last_workstreams {
            self.last_agents = agents;
            self.last_workstreams = workstreams;
            cx.notify();
        }
    }

    pub fn sync(&mut self, props: ServerStatusProps, cx: &mut Context<Self>) {
        if self.props != props {
            if !props.stats_enabled || props.practice {
                self.last_agents = None;
                self.last_workstreams = None;
            }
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

    fn current_view_in(&self, nav: &Navigation, cx: &App) -> Option<ServerStatsView> {
        if !self.props.stats_enabled || self.props.practice || !self.connected_and_idle(cx) {
            return None;
        }
        let stats = self.services.host_stats.read(cx).current(cx);
        let (agents, workstreams) =
            live_counts_in(nav, &self.services.workstreams, &self.leads, cx);
        server_stats_view(
            stats.as_ref(),
            agents,
            workstreams,
            self.swap_visibility.is_shown(),
        )
    }

    fn current_view(&self, cx: &App) -> Option<ServerStatsView> {
        if !self.props.stats_enabled || self.props.practice || !self.connected_and_idle(cx) {
            return None;
        }
        let stats = self.services.host_stats.read(cx).current(cx);
        let (agents, workstreams) =
            live_counts(&self.nav, &self.services.workstreams, &self.leads, cx);
        server_stats_view(
            stats.as_ref(),
            agents,
            workstreams,
            self.swap_visibility.is_shown(),
        )
    }

    fn plan_layout(
        &self,
        base_label: &str,
        named: Option<&str>,
        full_label: &str,
        view: Option<&ServerStatsView>,
        window: &Window,
    ) -> ServerBarPlan {
        if !self.props.stats_enabled || self.props.practice {
            return ServerBarPlan {
                label: if self.props.show_label {
                    LabelPlan::Full
                } else {
                    LabelPlan::Hidden
                },
                show_stats: false,
                show_memory: false,
                show_swap: false,
                show_counts: false,
            };
        }
        let budget_hard = self.props.budget_hard as f32;
        let budget_soft = self.props.budget_soft as f32;
        let base_w = measure_text(base_label, Type::Meta, None, window);
        let full_w = measure_text(full_label, Type::Meta, None, window);
        let named_min_w = match named {
            Some(name) => {
                let sample = min_named_sample(base_label, name);
                (measure_text(&sample, Type::Meta, None, window) + 2.0).min(full_w)
            }
            None => base_w,
        };
        let pick_label = |hard: f32, soft: f32| -> LabelPlan {
            if named.is_some() && hard >= named_min_w {
                fit_label(full_w, named_min_w, hard, soft)
            } else if hard >= base_w {
                LabelPlan::StatusOnly
            } else {
                LabelPlan::Hidden
            }
        };
        let Some(view) = view else {
            let avail_hard = budget_hard - SERVER_BASE_W - LABEL_GAP_W;
            let avail_soft = budget_soft - SERVER_BASE_W - LABEL_GAP_W;
            return ServerBarPlan {
                label: pick_label(avail_hard, avail_soft),
                show_stats: false,
                show_memory: false,
                show_swap: false,
                show_counts: false,
            };
        };
        let cpu_w = match &view.cpu {
            CpuReading::Percent { .. } => GRAPH_PART_W,
            CpuReading::Load { per_core } => {
                let text = per_core.map_or_else(|| "–".into(), |v| format!("{v:.2}"));
                10.0 + 12.0 + 5.0 + measure_text(&text, Type::Meta, None, window)
            }
        };
        let has_memory = view.memory.is_some();
        let mem_w = if has_memory { GRAPH_PART_W } else { 0.0 };
        let wants_swap = view.swap.is_some();
        let swap_w = if wants_swap { GRAPH_PART_W } else { 0.0 };
        let wants_counts =
            !self.props.compact && (view.agents.is_some() || view.workstreams.is_some());
        let counts_w = if wants_counts {
            10.0 + 1.0
                + view.agents.map_or(0.0, |n| {
                    10.0 + 12.0 + 5.0 + measure_text(&n.to_string(), Type::Meta, None, window)
                })
                + view.workstreams.map_or(0.0, |n| {
                    10.0 + 12.0 + 5.0 + measure_text(&n.to_string(), Type::Meta, None, window)
                })
        } else {
            0.0
        };
        let core = SERVER_BASE_W + READOUT_LEAD_W + cpu_w + mem_w;
        let avail_hard = budget_hard - core;
        let avail_soft = budget_soft - core;

        if wants_counts && avail_hard >= swap_w + counts_w + LABEL_GAP_W + named_min_w {
            let hard_label = avail_hard - swap_w - counts_w - LABEL_GAP_W;
            let soft_label = avail_soft - swap_w - counts_w - LABEL_GAP_W;
            return ServerBarPlan {
                label: if named.is_some() {
                    fit_label(full_w, named_min_w, hard_label, soft_label)
                } else {
                    LabelPlan::StatusOnly
                },
                show_stats: true,
                show_memory: has_memory,
                show_swap: wants_swap,
                show_counts: true,
            };
        }
        if avail_hard >= swap_w + LABEL_GAP_W + named_min_w {
            let hard_label = avail_hard - swap_w - LABEL_GAP_W;
            let soft_label = avail_soft - swap_w - LABEL_GAP_W;
            return ServerBarPlan {
                label: if named.is_some() {
                    fit_label(full_w, named_min_w, hard_label, soft_label)
                } else {
                    LabelPlan::StatusOnly
                },
                show_stats: true,
                show_memory: has_memory,
                show_swap: wants_swap,
                show_counts: false,
            };
        }
        if avail_hard >= swap_w + LABEL_GAP_W + base_w {
            return ServerBarPlan {
                label: LabelPlan::StatusOnly,
                show_stats: true,
                show_memory: has_memory,
                show_swap: wants_swap,
                show_counts: false,
            };
        }
        if avail_hard >= swap_w {
            return ServerBarPlan {
                label: LabelPlan::Hidden,
                show_stats: true,
                show_memory: has_memory,
                show_swap: wants_swap,
                show_counts: false,
            };
        }
        if avail_hard >= 0.0 {
            return ServerBarPlan {
                label: LabelPlan::Hidden,
                show_stats: true,
                show_memory: has_memory,
                show_swap: false,
                show_counts: false,
            };
        }
        if has_memory && avail_hard + mem_w >= 0.0 {
            return ServerBarPlan {
                label: LabelPlan::Hidden,
                show_stats: true,
                show_memory: false,
                show_swap: false,
                show_counts: false,
            };
        }
        ServerBarPlan {
            label: LabelPlan::Hidden,
            show_stats: false,
            show_memory: false,
            show_swap: false,
            show_counts: false,
        }
    }

    fn label_parts(&self, cx: &App) -> (String, Option<String>, Tone, String) {
        let c = self.services.connection.read(cx);
        if self.hosts.read(cx).updating {
            return (
                "updating".into(),
                None,
                Tone::Warn,
                "Updating server".into(),
            );
        }
        match c.status() {
            Status::Connected { outdated } => {
                let named = self.hosts.read(cx).link(cx).and_then(|l| l.name());
                let title = named
                    .as_deref()
                    .map_or("Connected to this machine".into(), |n| {
                        format!("Connected to {n}")
                    });
                let tone = if *outdated { Tone::Warn } else { Tone::Ok };
                ("connected".into(), named, tone, title)
            }
            Status::Connecting => (
                "connecting".into(),
                None,
                Tone::Warn,
                "Connecting to server".into(),
            ),
            Status::Lost { .. } if c.attempting() && c.halted().is_none() => (
                "retrying".into(),
                None,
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
                    None,
                    Tone::Warn,
                    "Server offline".into(),
                )
            }
            Status::Blocked { .. } => ("offline".into(), None, Tone::Bad, "Server offline".into()),
        }
    }

    fn tooltip_text(&self, view: Option<&ServerStatsView>, base: &str) -> String {
        match view.map(server_stats_summary).filter(|s| !s.is_empty()) {
            Some(summary) => format!("{base} · {summary}"),
            None => base.to_string(),
        }
    }

    fn tooltip_parts(&self, cx: &App) -> (String, String, Option<String>) {
        let (_, _, _, base) = self.label_parts(cx);
        let view = self.current_view(cx);
        let (head, metrics) = tooltip_lines(&base, view.as_ref());
        let full = self.tooltip_text(view.as_ref(), &base);
        (full, head, metrics)
    }

    pub fn dump(&self, nav: &Navigation, cx: &App) -> Value {
        let feed = self.services.host_stats.read(cx);
        let view = self.current_view_in(nav, cx);
        let (_, named, _, base) = self.label_parts(cx);
        let tooltip = self.tooltip_text(view.as_ref(), &base);
        let counts_shown = view.as_ref().is_some_and(|v| {
            self.last_plan.show_stats
                && self.last_plan.show_counts
                && (v.agents.is_some() || v.workstreams.is_some())
        });
        let swap_shown = view.as_ref().is_some_and(|v| {
            self.last_plan.show_stats && self.last_plan.show_swap && v.swap.is_some()
        });
        let label_shown = !matches!(self.last_plan.label, LabelPlan::Hidden);
        let label_name_shown = named.is_some()
            && matches!(
                self.last_plan.label,
                LabelPlan::Full | LabelPlan::Truncated(_)
            );
        let label_truncated = matches!(self.last_plan.label, LabelPlan::Truncated(_));
        json!({
            "enabled": self.props.stats_enabled,
            "polling": feed.polling(),
            "fetches": feed.fetches(cx),
            "renders": self.renders,
            "shown": view.is_some() && self.last_plan.show_stats,
            "labelShown": label_shown,
            "labelNameShown": label_name_shown,
            "labelTruncated": label_truncated,
            "countsShown": counts_shown,
            "swapShown": swap_shown,
            "tooltip": tooltip,
            "agents": view.as_ref().and_then(|v| v.agents),
            "workstreams": view.as_ref().and_then(|v| v.workstreams),
        })
    }
}

impl Render for ServerStatus {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let t = tokens(cx);
        let (base_label, named, tone, _) = self.label_parts(cx);
        let full_label = match named.as_deref() {
            Some(name) => format!("{base_label} · {name}"),
            None => base_label.clone(),
        };
        let updating = self.hosts.read(cx).updating;
        let view = self.current_view(cx);
        let plan = self.plan_layout(
            &base_label,
            named.as_deref(),
            &full_label,
            view.as_ref(),
            window,
        );
        self.last_plan = plan;
        let nav = self.nav.clone();
        let status_open = self.props.status_open;
        let weak = cx.weak_entity();
        let readout = view
            .filter(|_| plan.show_stats)
            .map(|v| render_readout(&v, plan, cx));
        let label_el = match plan.label {
            LabelPlan::Hidden => None,
            LabelPlan::StatusOnly => Some(div().whitespace_nowrap().child(base_label)),
            LabelPlan::Full => Some(div().whitespace_nowrap().child(full_label)),
            LabelPlan::Truncated(w) => Some(
                div()
                    .whitespace_nowrap()
                    .min_w_0()
                    .max_w(zpx(w))
                    .truncate()
                    .child(full_label),
            ),
        };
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
            .when(!status_open, |el| el.tooltip(status_tooltip(weak)))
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
            .children(label_el)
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

fn render_readout(view: &ServerStatsView, plan: ServerBarPlan, cx: &App) -> AnyElement {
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
    let counts = plan.show_counts && (view.agents.is_some() || view.workstreams.is_some());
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
                    .filter(|_| plan.show_memory)
                    .map(|pct| part(Key::Memory, stat_meter("stats-memory", pct, p), t)),
            )
            .children(
                view.swap
                    .filter(|_| plan.show_swap)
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
    leads: Entity<Query<(), Vec<LeadView>>>,
    stats_shown: bool,
    tab_activity_rev: u64,
    _subscriptions: Vec<Subscription>,
}

impl ServerPopover {
    pub fn new(
        nav: WeakEntity<Navigation>,
        services: Services,
        hosts: Entity<Hosts>,
        leads: Entity<Query<(), Vec<LeadView>>>,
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
        let ptys_sub = cx.observe(&services.ptys, |this, _, cx| {
            if this.stats_shown {
                cx.notify();
            }
        });
        let ws_sub = cx.observe(&services.workstreams, |_, _, cx| cx.notify());
        let leads_sub = cx.observe(&leads, |this, _, cx| {
            if this.stats_shown {
                cx.notify();
            }
        });
        let hosts_sub = cx.observe(&hosts, |_, _, cx| cx.notify());
        Self {
            nav,
            services,
            hosts,
            leads,
            stats_shown: false,
            tab_activity_rev: 0,
            _subscriptions: vec![
                host_sub,
                sessions_sub,
                ptys_sub,
                ws_sub,
                leads_sub,
                hosts_sub,
            ],
        }
    }

    pub fn sync(&mut self, stats_shown: bool, tab_activity_rev: u64, cx: &mut Context<Self>) {
        if self.stats_shown != stats_shown || self.tab_activity_rev != tab_activity_rev {
            self.stats_shown = stats_shown;
            self.tab_activity_rev = tab_activity_rev;
            cx.notify();
        }
    }

    pub fn counts_in(&self, nav: &Navigation, cx: &App) -> (Option<usize>, Option<usize>) {
        live_counts_in(nav, &self.services.workstreams, &self.leads, cx)
    }

    pub fn counts(&self, cx: &App) -> (Option<usize>, Option<usize>) {
        live_counts(&self.nav, &self.services.workstreams, &self.leads, cx)
    }
}

impl Render for ServerPopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let worktrees = Navigation::worktree_count(&self.services.workstreams, cx);
        let (agents, workstreams) = self.counts(cx);
        let host_stats = self
            .stats_shown
            .then(|| crate::features::hosts::menu::MenuHostStats {
                stats: self.services.host_stats.read(cx).current(cx),
                agents,
                workstreams,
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
