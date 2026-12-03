//! `HostMeters.tsx`: the host's CPU, memory and swap as btop-style meters, and `hostRows`, the
//! plain rows shown until the server has a CPU sample.

use gpui::{
    canvas, div, fill, linear_color_stop, linear_gradient, point, size, AnyElement, App, Bounds,
    Corners, Hsla, IntoElement, ParentElement as _, Pixels, Rgba, Styled as _, Window,
};
use hyprlayer_models::HostStats;
use hyprlayer_ui::fonts;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{mode, tokens, Mode};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

const SPARK_SLOTS: usize = 40;
const LABEL_W: f32 = 52.0;
const PERCENT_W: f32 = 38.0;
const GAP: f32 = 8.0;

/// `--color-meter-*`: btop's fixed scale, not the theme's `ok`, which a palette may remap.
#[derive(Clone, Copy)]
struct Palette {
    track: Hsla,
    cache: Hsla,
    ok: Hsla,
    warn: Hsla,
    bad: Hsla,
    warn_ink: Hsla,
    bad_ink: Hsla,
    panel: Hsla,
    ink: Hsla,
}

/// `color-mix(in srgb, a p, b)`.
fn mix(a: Hsla, b: Hsla, p: f32) -> Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    let lerp = |x: f32, y: f32| x * p + y * (1.0 - p);
    Rgba {
        r: lerp(a.r, b.r),
        g: lerp(a.g, b.g),
        b: lerp(a.b, b.b),
        a: 1.0,
    }
    .into()
}

fn hex(v: u32) -> Hsla {
    gpui::rgb(v).into()
}

fn palette(cx: &App) -> Palette {
    let t = tokens(cx);
    let light = mode(cx) == Mode::Light;
    let pick = |dark: u32, lit: u32| hex(if light { lit } else { dark });
    Palette {
        track: mix(t.ink_dim, t.panel, if light { 0.13 } else { 0.16 }),
        cache: mix(t.info, t.panel, if light { 0.35 } else { 0.45 }),
        ok: pick(0x57c23a, 0x368813),
        warn: pick(0xf2b92f, 0xe0a400),
        bad: pick(0xff4d68, 0xef0028),
        warn_ink: pick(0xf2b92f, 0x7a5a00),
        bad_ink: pick(0xff7389, 0xb80020),
        panel: t.panel,
        ink: t.ink,
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Ok,
    Warn,
    Bad,
}

fn tone(percent: f32) -> Tone {
    match percent {
        p if p >= 90.0 => Tone::Bad,
        p if p >= 70.0 => Tone::Warn,
        _ => Tone::Ok,
    }
}

impl Palette {
    fn fill(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Ok => self.ok,
            Tone::Warn => self.warn,
            Tone::Bad => self.bad,
        }
    }

    fn ink(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Ok => self.ink,
            Tone::Warn => self.warn_ink,
            Tone::Bad => self.bad_ink,
        }
    }
}

pub fn format_percent(percent: f32) -> String {
    if percent > 0.0 && percent < 1.0 {
        "<1%".into()
    } else {
        format!("{}%", percent.round())
    }
}

/// `formatBytes`: decimal units, as Finder reports sizes; never "1000 MB".
pub fn format_bytes(bytes: f64) -> String {
    const UNITS: [(f64, &str, usize); 4] = [
        (1e12, "TB", 1),
        (1e9, "GB", 1),
        (1e6, "MB", 0),
        (1e3, "KB", 0),
    ];
    if !bytes.is_finite() || bytes < 1e3 {
        return format!("{} B", bytes.max(0.0).round());
    }
    let at = UNITS
        .iter()
        .position(|u| bytes >= u.0)
        .unwrap_or(UNITS.len() - 1);
    let rounded = |i: usize| format!("{:.*}", UNITS[i].2, bytes / UNITS[i].0);
    let at = match rounded(at).parse::<f64>() {
        Ok(v) if at > 0 && v >= 1000.0 => at - 1,
        _ => at,
    };
    format!("{} {}", rounded(at), UNITS[at].1)
}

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

/// Device pixels per CSS pixel: the display's scale times the zoom.
fn device_per_css(window: &Window) -> f32 {
    window.scale_factor() * f32::from(zpx(1.0).to_pixels(window.rem_size()))
}

/// `[start, end)` device-pixel spans for `count` slots filling `total` device pixels with `gap`
/// between them. Every gap is the same; the leftover pixels spread one each over the slots, so
/// the spans end exactly at `total`.
fn slot_spans(total: i32, count: usize, gap: i32) -> Vec<(i32, i32)> {
    let n = count as i32;
    let free = (total - gap * (n - 1)).max(0);
    (0..n)
        .map(|i| {
            let at = |k: i32| k * gap + (k * free) / n;
            (at(i), at(i + 1) - gap)
        })
        .collect()
}

/// `[start, end)` device-pixel spans for the meter's ticks across `width` device pixels: a
/// `line`-wide tick every `step`, the first at `step - line`, as `.host-meter-ticks` draws them.
fn tick_spans(width: i32, step: i32, line: i32) -> Vec<(i32, i32)> {
    let (step, line) = (step.max(line + 1), line.max(1));
    std::iter::successors(Some(step - line), |x| Some(x + step))
        .take_while(|&x| x < width)
        .map(|x| (x, (x + line).min(width)))
        .collect()
}

/// The device-pixel edges of `bounds`, each rounded on its own so neighbors share an edge.
fn device_edges(bounds: Bounds<Pixels>, scale: f32) -> (i32, i32, i32, i32) {
    let dev = |v: Pixels| (f32::from(v) * scale).round() as i32;
    (
        dev(bounds.left()),
        dev(bounds.top()),
        dev(bounds.right()),
        dev(bounds.bottom()),
    )
}

fn logical_rect(scale: f32, x0: i32, y0: i32, x1: i32, y1: i32) -> Bounds<Pixels> {
    let lp = |v: i32| gpui::px(v as f32 / scale);
    Bounds {
        origin: point(lp(x0), lp(y0)),
        size: size(lp(x1 - x0), lp(y1 - y0)),
    }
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

/// The bar: a track, the cache behind, the fill revealing btop's gradient, and 1 px ticks every 6.
fn meter(percent: f32, behind: Option<f32>, p: Palette) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let rem = window.rem_size();
            let unit = |v: f32| zpx(v).to_pixels(rem);
            let radius = unit(2.0);
            let left = Corners {
                top_left: radius,
                bottom_left: radius,
                ..Default::default()
            };
            window.paint_quad(fill(bounds, p.track).corner_radii(radius));
            let part = |share: f32| Bounds {
                origin: bounds.origin,
                size: size(bounds.size.width * share, bounds.size.height),
            };
            if let Some(share) = behind {
                window.paint_quad(fill(part(share), p.cache).corner_radii(left));
            }
            let shown = part(percent / 100.0);
            let span = |from: f32, to: f32| Bounds {
                origin: point(bounds.origin.x + bounds.size.width * from, bounds.origin.y),
                size: size(bounds.size.width * (to - from), bounds.size.height),
            };
            let cool = linear_gradient(
                90.0,
                linear_color_stop(p.ok, 0.50 / 0.72),
                linear_color_stop(p.warn, 1.0),
            );
            let hot = linear_gradient(
                90.0,
                linear_color_stop(p.warn, 0.0),
                linear_color_stop(p.bad, 0.20 / 0.28),
            );
            window.with_content_mask(Some(gpui::ContentMask { bounds: shown }), |window| {
                window.paint_quad(fill(span(0.0, 0.72), cool).corner_radii(left));
                window.paint_quad(fill(span(0.72, 1.0), hot));
            });
            let scale = window.scale_factor();
            let per_css = device_per_css(window);
            let (x0, y0, x1, y1) = device_edges(bounds, scale);
            let step = (6.0 * per_css).round() as i32;
            let line = per_css.round().max(1.0) as i32;
            for (from, to) in tick_spans(x1 - x0, step, line) {
                window.paint_quad(fill(
                    logical_rect(scale, x0 + from, y0, x0 + to, y1),
                    p.panel,
                ));
            }
        },
    )
    .flex_1()
    .min_w_0()
    .h(zpx(8.0))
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
            .child(meter(percent, behind, p))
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
    let p = palette(cx);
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

    #[test]
    fn meter_ticks_are_evenly_spaced_in_whole_device_pixels() {
        // A 157 CSS px meter at 1.6x: 251 device px, a 2 px tick every 10 px.
        let spans = tick_spans(251, 10, 2);
        assert_eq!(spans[0], (8, 10));
        assert!(spans.iter().all(|(a, b)| b - a == 2));
        assert!(gaps(&spans).iter().all(|&g| g == 8));
        assert_eq!(spans.last().unwrap(), &(248, 250));
        assert_eq!(tick_spans(12, 6, 1), vec![(5, 6), (11, 12)]);
    }

    #[test]
    fn a_tick_at_the_end_is_clipped_to_the_width() {
        assert_eq!(tick_spans(9, 10, 2).last(), Some(&(8, 9)));
    }
}
