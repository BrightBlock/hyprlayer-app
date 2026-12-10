//! The segmented meter: a track, a fill and 1 px ticks every 6 CSS px, snapped to device pixels.
//! Server health and the board table share it, and every color comes from the theme's tokens.

use gpui::{
    canvas, fill, linear_color_stop, linear_gradient, point, size, App, Bounds, Canvas, Corners,
    Hsla, Pixels, Rgba, Styled as _, Window,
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
    pub panel: Hsla,
    pub ink: Hsla,
}

/// `color-mix(in srgb, a p, b)`.
pub fn mix(a: Hsla, b: Hsla, p: f32) -> Hsla {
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

impl Palette {
    pub fn of(t: &Tokens, mode: Mode) -> Self {
        let light = mode == Mode::Light;
        Self {
            track: mix(t.ink_dim, t.panel, if light { 0.13 } else { 0.16 }),
            cache: mix(t.info, t.panel, if light { 0.35 } else { 0.45 }),
            ok: t.ok,
            warn: t.warn,
            bad: t.bad,
            warn_ink: t.warn_ink,
            bad_ink: t.bad_ink,
            panel: t.panel,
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

/// The bar: a track, the cache behind, the fill, and 1 px ticks every 6 CSS px. The caller sizes
/// it; the default height is 8 CSS px.
pub fn meter(percent: f32, behind: Option<f32>, fill_with: Fill, p: Palette) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let rem = window.rem_size();
            let radius = zpx(2.0).to_pixels(rem);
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
            let shown = part(percent.clamp(0.0, 100.0) / 100.0);
            let span = |from: f32, to: f32| Bounds {
                origin: point(bounds.origin.x + bounds.size.width * from, bounds.origin.y),
                size: size(bounds.size.width * (to - from), bounds.size.height),
            };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn gaps(spans: &[(i32, i32)]) -> Vec<i32> {
        spans.windows(2).map(|w| w[1].0 - w[0].1).collect()
    }

    #[test]
    fn slots_have_equal_gaps_and_fill_the_width() {
        for scale in [1.0_f32, 1.25, 1.5, 1.6, 2.0] {
            let total = (200.0 * scale).round() as i32;
            let gap = scale.round().max(1.0) as i32;
            let spans = slot_spans(total, 40, gap);
            assert_eq!(spans.len(), 40);
            assert_eq!(spans[0].0, 0, "at {scale}x");
            assert_eq!(spans.last().unwrap().1, total, "at {scale}x");
            assert!(gaps(&spans).iter().all(|&g| g == gap), "at {scale}x");
            let widths: Vec<i32> = spans.iter().map(|(a, b)| b - a).collect();
            let (lo, hi) = (widths.iter().min().unwrap(), widths.iter().max().unwrap());
            assert!(hi - lo <= 1, "slots differ by at most a pixel at {scale}x");
        }
    }

    #[test]
    fn ticks_are_evenly_spaced_in_whole_device_pixels() {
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

    #[test]
    fn tones_turn_amber_at_70_and_red_at_90() {
        assert_eq!(tone(69.9), Tone::Ok);
        assert_eq!(tone(WARN_AT), Tone::Warn);
        assert_eq!(tone(89.9), Tone::Warn);
        assert_eq!(tone(FULL_AT), Tone::Bad);
    }

    #[test]
    fn the_palette_comes_from_the_theme_tokens() {
        let (dark, light) = (Tokens::dark(), Tokens::light());
        let (d, l) = (
            Palette::of(&dark, Mode::Dark),
            Palette::of(&light, Mode::Light),
        );
        assert_eq!(d.ok, dark.ok);
        assert_eq!(l.warn_ink, light.warn_ink);
        assert_ne!(d.ok, l.ok);
        let remapped = Tokens {
            ok: Tokens::dark().bad,
            ..dark
        };
        assert_eq!(Palette::of(&remapped, Mode::Dark).ok, dark.bad);
    }
}
