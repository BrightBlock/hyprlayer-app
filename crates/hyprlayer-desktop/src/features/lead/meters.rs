//! `HostMeters.tsx`: the host's CPU, memory and swap as btop-style meters, and `hostRows`, the
//! plain rows shown until the server has a CPU sample.

use gpui::{
    canvas, div, fill, AnyElement, App, Bounds, Corners, IntoElement, ParentElement as _, Pixels,
    Styled as _, Window,
};
use hyprlayer_models::HostStats;
use hyprlayer_ui::fonts;
use hyprlayer_ui::meter::{
    device_edges, device_per_css, logical_rect, meter, slot_spans, tone, Fill, Palette,
};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

const SPARK_SLOTS: usize = 40;
const LABEL_W: f32 = 52.0;
const PERCENT_W: f32 = 38.0;
const GAP: f32 = 8.0;

pub fn format_percent(percent: f32) -> String {
    if percent > 0.0 && percent < 1.0 {
        "<1%".into()
    } else {
        format!("{}%", percent.round())
    }
}

use crate::format::format_bytes;

/// "11.9 of 62.4 GB", or "433 MB of 125 GB" when the units differ.
fn of_total(used: f64, total: f64) -> String {
    let used_text = format_bytes(used);
    let total_text = format_bytes(total);
    match used_text.split_once(' ') {
        Some((value, unit)) if total_text.ends_with(&format!(" {unit}")) => {
            format!("{value} of {total_text}")
        }
        _ => format!("{used_text} of {total_text}"),
    }
}

/// `hostRows`.
pub fn host_rows(stats: &HostStats) -> [(&'static str, String); 3] {
    let load = stats.load.map_or("n/a".to_string(), |l| {
        l.iter()
            .map(|n| format!("{n:.2}"))
            .collect::<Vec<_>>()
            .join(" ")
    });
    let used = |a: f64, b: f64| {
        if b > 0.0 {
            format!("{} of {}", format_bytes(a), format_bytes(b))
        } else {
            "none".into()
        }
    };
    [
        ("Load", format!("{load} ({} cores)", stats.cpus)),
        ("Memory", used(stats.memory_used, stats.memory_total)),
        ("Swap", used(stats.swap_used, stats.swap_total)),
    ]
}

/// Memory that is neither used nor free: file cache, which the kernel gives back on demand.
fn cache_bytes(stats: &HostStats) -> Option<f64> {
    let free = stats.memory_free?;
    (stats.memory_total > 0.0).then(|| (stats.memory_total - stats.memory_used - free).max(0.0))
}

fn percent_of(part: f64, whole: f64) -> f32 {
    ((part / whole) * 100.0).clamp(0.0, 100.0) as f32
}

fn caption(cx: &App) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(zpx(8.0))
        .gap_y(zpx(2.0))
        .pl(zpx(LABEL_W + GAP))
        .typed(Type::Meta)
        .text_color(tokens(cx).ink_dim)
}

fn label(text: &'static str, cx: &App) -> gpui::Div {
    div()
        .w(zpx(LABEL_W))
        .flex_none()
        .typed(Type::Meta)
        .text_color(tokens(cx).ink_dim)
        .child(text)
}

fn meter_row(
    id: &'static str,
    name: &'static str,
    percent: f32,
    behind: Option<f32>,
    p: Palette,
    cx: &App,
) -> AnyElement {
    tracked(
        id,
        div()
            .relative()
            .flex()
            .items_center()
            .gap(zpx(GAP))
            .child(label(name, cx))
            .child(meter(percent, behind, Fill::Gradient, p).flex_1().min_w_0())
            .child(
                div()
                    .w(zpx(PERCENT_W))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .typed(Type::UiSm)
                    .font_family(fonts::MONO)
                    .tabular()
                    .text_color(p.ink(tone(percent)))
                    .child(format_percent(percent)),
            ),
    )
    .into_any_element()
}

/// The CPU's last 2 minutes, one bar per 3 s sample, newest on the right.
fn sparkline(samples: &[f32], p: Palette) -> impl IntoElement {
    let recent: Vec<f32> = samples
        .iter()
        .skip(samples.len().saturating_sub(SPARK_SLOTS))
        .copied()
        .collect();
    div().pl(zpx(LABEL_W + GAP)).pr(zpx(PERCENT_W + GAP)).child(
        canvas(
            |_, _, _| {},
            move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                let scale = window.scale_factor();
                let gap = device_per_css(window).round().max(1.0) as i32;
                let (x0, y0, x1, y1) = device_edges(bounds, scale);
                let spans = slot_spans(x1 - x0, SPARK_SLOTS, gap);
                let empty = SPARK_SLOTS - recent.len();
                let radius = zpx(1.0).to_pixels(window.rem_size());
                let top = Corners {
                    top_left: radius,
                    top_right: radius,
                    ..Default::default()
                };
                for (&(from, to), v) in spans[empty..].iter().zip(&recent) {
                    let height = ((y1 - y0) as f32 * (v.max(3.0) / 100.0)).round() as i32;
                    let bar = logical_rect(scale, x0 + from, y1 - height.max(1), x0 + to, y1);
                    window.paint_quad(fill(bar, p.fill(tone(*v))).corner_radii(top));
                }
            },
        )
        .w_full()
        .h(zpx(22.0)),
    )
}

/// `HostMeters`, for a host whose CPU usage is known.
pub fn host_meters(stats: &HostStats, cpu: f32, cx: &App) -> AnyElement {
    let p = Palette::current(cx);
    let t = tokens(cx);
    let per_core = stats
        .load
        .map(|l| format!("load {:.2}/core", l[0] / f64::from(stats.cpus.max(1))));
    let cpu_block = div()
        .flex()
        .flex_col()
        .gap(zpx(6.0))
        .child(meter_row("lead-host:cpu", "CPU", cpu, None, p, cx))
        .child(sparkline(
            stats.cpu_history.as_deref().unwrap_or_default(),
            p,
        ))
        .child(
            caption(cx)
                .children(per_core.map(|t| div().whitespace_nowrap().child(t)))
                .child(
                    div()
                        .ml_auto()
                        .pr(zpx(PERCENT_W + GAP))
                        .whitespace_nowrap()
                        .child("last 2 min"),
                ),
        );
    let memory = (stats.memory_total > 0.0).then(|| {
        let cache = cache_bytes(stats);
        let behind = cache.map(|c| ((stats.memory_used + c) / stats.memory_total).min(1.0) as f32);
        let percent = percent_of(stats.memory_used, stats.memory_total);
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(meter_row(
                "lead-host:memory",
                "Memory",
                percent,
                behind,
                p,
                cx,
            ))
            .child(
                // Each value stays on one line; in a narrow panel the cache half moves under it.
                caption(cx)
                    .child(
                        div()
                            .whitespace_nowrap()
                            .child(of_total(stats.memory_used, stats.memory_total)),
                    )
                    .children(cache.map(|c| {
                        div()
                            .ml_auto()
                            .pr(zpx(PERCENT_W + GAP))
                            .flex()
                            .items_center()
                            .gap(zpx(5.0))
                            .child(
                                div()
                                    .size(zpx(7.0))
                                    .flex_none()
                                    .rounded(zpx(1.0))
                                    .bg(p.cache),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .child(format!("{} cache", format_bytes(c))),
                            )
                    })),
            )
    });
    let swap = if stats.swap_total > 0.0 {
        let percent = percent_of(stats.swap_used, stats.swap_total);
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(meter_row("lead-host:swap", "Swap", percent, None, p, cx))
            .child(
                caption(cx).child(
                    div()
                        .whitespace_nowrap()
                        .child(of_total(stats.swap_used, stats.swap_total)),
                ),
            )
    } else {
        div().child(tracked(
            "lead-host:swap",
            div()
                .relative()
                .flex()
                .items_center()
                .gap(zpx(GAP))
                .child(label("Swap", cx))
                .child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child("none on this host"),
                ),
        ))
    };
    div()
        .flex()
        .flex_col()
        .gap(zpx(14.0))
        .px(zpx(12.0))
        .pb(zpx(16.0))
        .font_family(fonts::MONO)
        .tabular()
        .child(cpu_block)
        .children(memory)
        .child(swap)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gaps(spans: &[(i32, i32)]) -> Vec<i32> {
        spans.windows(2).map(|w| w[1].0 - w[0].1).collect()
    }

    #[test]
    fn sparkline_slots_have_equal_gaps_and_fill_the_width() {
        // A 200 CSS px sparkline at 1x, 1.25x, 1.5x, 1.6x and 2x.
        for scale in [1.0_f32, 1.25, 1.5, 1.6, 2.0] {
            let total = (200.0 * scale).round() as i32;
            let gap = scale.round().max(1.0) as i32;
            let spans = slot_spans(total, SPARK_SLOTS, gap);
            assert_eq!(spans.len(), SPARK_SLOTS);
            assert_eq!(spans[0].0, 0, "at {scale}x");
            assert_eq!(spans.last().unwrap().1, total, "at {scale}x");
            assert!(gaps(&spans).iter().all(|&g| g == gap), "at {scale}x");
            let widths: Vec<i32> = spans.iter().map(|(a, b)| b - a).collect();
            let (lo, hi) = (widths.iter().min().unwrap(), widths.iter().max().unwrap());
            assert!(
                hi - lo <= 1,
                "slots differ by at most a device pixel at {scale}x"
            );
        }
    }
}
