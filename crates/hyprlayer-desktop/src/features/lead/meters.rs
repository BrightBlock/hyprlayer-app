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

fn caption(cx: &App) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(zpx(8.0))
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
            let (step, line) = (unit(6.0), unit(1.0));
            let mut x = bounds.origin.x + unit(5.0);
            while x < bounds.origin.x + bounds.size.width {
                let tick = Bounds {
                    origin: point(x, bounds.origin.y),
                    size: size(line, bounds.size.height),
                };
                window.paint_quad(fill(tick, p.panel));
                x += step;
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
                let gap = zpx(1.0).to_pixels(window.rem_size());
                let slots = SPARK_SLOTS as f32;
                let slot = (bounds.size.width - gap * (slots - 1.0)) / slots;
                let empty = SPARK_SLOTS - recent.len();
                let radius = zpx(1.0).to_pixels(window.rem_size());
                for (i, v) in recent.iter().enumerate() {
                    let height = bounds.size.height * (v.max(3.0) / 100.0);
                    let x = bounds.origin.x + (slot + gap) * (empty + i) as f32;
                    let bar = Bounds {
                        origin: point(x, bounds.origin.y + bounds.size.height - height),
                        size: size(slot, height),
                    };
                    let top = Corners {
                        top_left: radius,
                        top_right: radius,
                        ..Default::default()
                    };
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
                .children(per_core)
                .child(div().ml_auto().pr(zpx(PERCENT_W + GAP)).child("last 2 min")),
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
                // Both halves shrink and wrap, as the webview's flex items do in a narrow panel.
                caption(cx)
                    .child(
                        div()
                            .min_w_0()
                            .child(of_total(stats.memory_used, stats.memory_total)),
                    )
                    .children(cache.map(|c| {
                        div()
                            .min_w_0()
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
                            .child(div().min_w_0().child(format!("{} cache", format_bytes(c))))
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
            .child(caption(cx).child(of_total(stats.swap_used, stats.swap_total)))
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
