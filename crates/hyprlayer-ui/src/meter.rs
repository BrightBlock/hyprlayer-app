//! The segmented meter: a track, a fill and 1 px ticks every 6 CSS px, snapped to device pixels.
//! Server health and the board table share it, and every color comes from the theme's tokens.

use gpui::{
    canvas, fill, linear_color_stop, linear_gradient, point, size, App, Bounds, Canvas, Corners,
    Hsla, Pixels, Styled as _, Window,
};

use crate::scale::zpx;
use crate::theme::{mode, tokens, Mode, Tokens};

/// Usage reads amber from this percent, red from the next.
pub const WARN_AT: f32 = 70.0;
pub const FULL_AT: f32 = 90.0;

/// A meter's colors, derived from the active theme's tokens.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub track: Hsla,
    pub cache: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub bad: Hsla,
    pub warn_ink: Hsla,
    pub bad_ink: Hsla,
    pub ink: Hsla,
}

impl Palette {
    pub fn of(t: &Tokens, mode: Mode) -> Self {
        let light = mode == Mode::Light;
        Self {
            track: t.ink_dim.opacity(if light { 0.13 } else { 0.16 }),
            cache: t.info.opacity(if light { 0.35 } else { 0.45 }),
            ok: t.ok,
            warn: t.warn,
            bad: t.bad,
            warn_ink: t.warn_ink,
            bad_ink: t.bad_ink,
            ink: t.ink,
        }
    }

    pub fn current(cx: &App) -> Self {
        Self::of(&tokens(cx), mode(cx))
    }

    pub fn fill(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Ok => self.ok,
            Tone::Warn => self.warn,
            Tone::Bad => self.bad,
        }
    }

    pub fn ink(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Ok => self.ink,
            Tone::Warn => self.warn_ink,
            Tone::Bad => self.bad_ink,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
}

pub fn tone(percent: f32) -> Tone {
    match percent {
        p if p >= FULL_AT => Tone::Bad,
        p if p >= WARN_AT => Tone::Warn,
        _ => Tone::Ok,
    }
}

/// How the filled part is colored.
#[derive(Clone, Copy, Debug)]
pub enum Fill {
    /// Green through amber to red across the whole width, revealed by the percent.
    Gradient,
    Solid(Hsla),
}

/// Device pixels per CSS pixel: the display's scale times the zoom.
pub fn device_per_css(window: &Window) -> f32 {
    window.scale_factor() * f32::from(zpx(1.0).to_pixels(window.rem_size()))
}

/// `[start, end)` device-pixel spans for `count` slots filling `total` device pixels with `gap`
/// between them. Every gap is the same; the leftover pixels spread one each over the slots, so
/// the spans end exactly at `total`.
pub fn slot_spans(total: i32, count: usize, gap: i32) -> Vec<(i32, i32)> {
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
pub fn tick_spans(width: i32, step: i32, line: i32) -> Vec<(i32, i32)> {
    let (step, line) = (step.max(line + 1), line.max(1));
    std::iter::successors(Some(step - line), |x| Some(x + step))
        .take_while(|&x| x < width)
        .map(|x| (x, (x + line).min(width)))
        .collect()
}

/// The `[start, end)` device-pixel spans between the ticks across `width`: what the meter paints.
pub fn bar_spans(width: i32, step: i32, line: i32) -> Vec<(i32, i32)> {
    let ticks = tick_spans(width, step, line);
    let starts = std::iter::once(0).chain(ticks.iter().map(|&(_, end)| end));
    let ends = ticks
        .iter()
        .map(|&(start, _)| start)
        .chain(std::iter::once(width));
    starts.zip(ends).filter(|(a, b)| a < b).collect()
}

/// The device-pixel edges of `bounds`, each rounded on its own so neighbors share an edge.
pub fn device_edges(bounds: Bounds<Pixels>, scale: f32) -> (i32, i32, i32, i32) {
    let dev = |v: Pixels| (f32::from(v) * scale).round() as i32;
    (
        dev(bounds.left()),
        dev(bounds.top()),
        dev(bounds.right()),
        dev(bounds.bottom()),
    )
}

pub fn logical_rect(scale: f32, x0: i32, y0: i32, x1: i32, y1: i32) -> Bounds<Pixels> {
    let lp = |v: i32| gpui::px(v as f32 / scale);
    Bounds {
        origin: point(lp(x0), lp(y0)),
        size: size(lp(x1 - x0), lp(y1 - y0)),
    }
}

/// The bar: a track, the cache behind, the fill, and a 1 px gap every 6 CSS px. Each part is
/// painted only between the gaps, so the row behind the meter shows through them. The caller
/// sizes it; the default height is 8 CSS px.
pub fn meter(percent: f32, behind: Option<f32>, fill_with: Fill, p: Palette) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let radius = zpx(2.0).to_pixels(window.rem_size());
            let left = Corners {
                top_left: radius,
                bottom_left: radius,
                ..Default::default()
            };
            let right = Corners {
                top_right: radius,
                bottom_right: radius,
                ..Default::default()
            };
            let span = |from: f32, to: f32| Bounds {
                origin: point(bounds.origin.x + bounds.size.width * from, bounds.origin.y),
                size: size(bounds.size.width * (to - from), bounds.size.height),
            };
            let cached = behind.unwrap_or(0.0).clamp(0.0, 1.0);
            let shown = span(0.0, percent.clamp(0.0, 100.0) / 100.0);
            let scale = window.scale_factor();
            let per_css = device_per_css(window);
            let (x0, y0, x1, y1) = device_edges(bounds, scale);
            let step = (6.0 * per_css).round() as i32;
            let line = per_css.round().max(1.0) as i32;
            for (from, to) in bar_spans(x1 - x0, step, line) {
                let piece = logical_rect(scale, x0 + from, y0, x0 + to, y1);
                window.with_content_mask(Some(gpui::ContentMask { bounds: piece }), |window| {
                    let track = fill(span(cached, 1.0), p.track);
                    window.paint_quad(match cached > 0.0 {
                        true => track.corner_radii(right),
                        false => track.corner_radii(radius),
                    });
                    if cached > 0.0 {
                        window.paint_quad(fill(span(0.0, cached), p.cache).corner_radii(left));
                    }
                    window.with_content_mask(Some(gpui::ContentMask { bounds: shown }), |window| {
                        match fill_with {
                            Fill::Solid(color) => {
                                window.paint_quad(fill(span(0.0, 1.0), color).corner_radii(left));
                            }
                            Fill::Gradient => {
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
                                window.paint_quad(fill(span(0.0, 0.72), cool).corner_radii(left));
                                window.paint_quad(fill(span(0.72, 1.0), hot));
                            }
                        }
                    });
                });
            }
        },
    )
    .h(zpx(8.0))
}

/// One segment per slot, the first `done` filled with `color`, the rest the track.
pub fn segments(done: u32, total: u32, color: Hsla, p: Palette) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let scale = window.scale_factor();
            let gap = (device_per_css(window) * 2.0).round().max(1.0) as i32;
            let radius = zpx(1.0).to_pixels(window.rem_size());
            let (x0, y0, x1, y1) = device_edges(bounds, scale);
            for (i, (from, to)) in slot_spans(x1 - x0, total as usize, gap)
                .into_iter()
                .enumerate()
            {
                let tint = if (i as u32) < done { color } else { p.track };
                window.paint_quad(
                    fill(logical_rect(scale, x0 + from, y0, x0 + to, y1), tint)
                        .corner_radii(radius),
                );
            }
        },
    )
    .h(zpx(8.0))
}
