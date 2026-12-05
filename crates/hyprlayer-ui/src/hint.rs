//! Pixel hinting for 24-grid glyphs. At 12–18px the template's strokes are under or just over one
//! device pixel and their straight runs land between pixels, so each smears over two grey rows.
//! `hint` redraws a glyph in the device pixels it covers: strokes at least one pixel wide, and
//! every straight edge and curve extreme moved onto the grid, symmetrically about the centre.

use std::fmt::Write as _;

use usvg::tiny_skia_path::{PathSegment, Point, Transform};
use usvg::{FillRule, LineCap, LineJoin, Node, Path};

/// Device pixels within which two coordinates are the same.
const SAME: f32 = 0.01;
/// Grid units under which a path is a dot, placed by its centre and never reshaped.
const DOT: f32 = 2.5;

/// The stroke drawn for one that measures `raw` device pixels: never under a pixel, and a whole
/// number when it is within a quarter of one.
fn pen(raw: f32) -> f32 {
    match (raw < 1.0, (raw - raw.round()).abs() <= 0.25) {
        (true, _) => 1.0,
        (false, true) => raw.round(),
        (false, false) => raw,
    }
}

/// Where a centreline at `at` goes so a `width` stroke starts on a pixel boundary (a fill edge has
/// no width). Offsets from the centre round away from zero, so mirrored edges stay mirrored.
fn snap(at: f32, width: f32, side: f32) -> f32 {
    let half = width / 2.0;
    let middle = side / 2.0;
    let centre = (middle - half + 0.5 + SAME).floor() + half;
    let offset = at - middle;
    let steps = (offset.abs() + SAME).round().copysign(offset);
    (centre + steps).clamp(half, (side - half).max(half))
}

/// A monotone map of one axis through its snapped edges, shifting rigidly outside them.
struct Axis(Vec<(f32, f32)>);

impl Axis {
    fn new(mut edges: Edges, side: f32) -> Self {
        edges.sort_by(|a, b| a.0.total_cmp(&b.0));
        edges.dedup_by(|next, kept| next.0 - kept.0 < SAME);
        let knots = edges
            .into_iter()
            .fold(Vec::new(), |mut knots, (at, width)| {
                let floor = knots.last().map_or(0.0, |&(_, to)| to);
                knots.push((at, snap(at, width, side).max(floor)));
                knots
            });
        Self(knots)
    }

    fn map(&self, v: f32) -> f32 {
        let after = self.0.partition_point(|&(at, _)| at < v);
        match (after.checked_sub(1).map(|i| self.0[i]), self.0.get(after)) {
            (Some((a, to_a)), Some(&(b, to_b))) => to_a + (v - a) * (to_b - to_a) / (b - a),
            (Some((a, to)), None) | (None, Some(&(a, to))) => v + to - a,
            (None, None) => v,
        }
    }
}

/// Places a row of evenly spaced dots (the keyboard's keys) a whole number of pixels apart about
/// the middle one, as snapping each alone leaves uneven gaps. A pitch far from whole is left
/// alone: rounding it would resize the row too much.
fn even(shapes: &mut [Shape], x: &Axis) {
    let mut at: Vec<f32> = shapes
        .iter()
        .filter_map(|shape| shape.dot.map(|dot| dot.centre.x))
        .collect();
    at.sort_by(f32::total_cmp);
    at.dedup_by(|next, kept| *next - *kept < SAME);
    if at.len() < 4 {
        return;
    }
    let spacing = at[1] - at[0];
    let pitch = spacing.round().max(1.0);
    let regular = at.windows(2).all(|d| (d[1] - d[0] - spacing).abs() < SAME);
    if !regular || (spacing - pitch).abs() > 0.34 {
        return;
    }
    let middle = at.len() / 2;
    let base = x.map(at[middle]);
    for dot in shapes.iter_mut().filter_map(|shape| shape.dot.as_mut()) {
        if let Some(index) = at.iter().position(|v| (*v - dot.centre.x).abs() < SAME) {
            dot.column = Some(base + (index as f32 - middle as f32) * pitch);
        }
    }
}

/// `(coordinate, stroke width)` pairs along one axis.
type Edges = Vec<(f32, f32)>;

/// One path in device pixels.
struct Shape {
    segments: Vec<PathSegment>,
    dot: Option<Dot>,
    fill: Option<(f32, FillRule)>,
    stroke: Option<Pen>,
}

/// A dot's centre, and its device size before the stroke.
#[derive(Clone, Copy)]
struct Dot {
    centre: Point,
    width: f32,
    height: f32,
    /// Where `even` put the centre across, when it did.
    column: Option<f32>,
}

struct Pen {
    width: f32,
    opacity: f32,
    cap: LineCap,
    join: LineJoin,
    miter: f32,
}

impl Shape {
    fn of(path: &Path, scale: f32) -> Option<Self> {
        let to_device = path
            .abs_transform()
            .post_concat(Transform::from_scale(scale, scale));
        let stroke = match path.stroke() {
            Some(s) if s.dasharray().is_some() => return None,
            stroke => stroke.map(|s| Pen {
                width: pen(s.width().get() * to_device.sx.hypot(to_device.ky)),
                opacity: s.opacity().get(),
                cap: s.linecap(),
                join: s.linejoin(),
                miter: s.miterlimit().get(),
            }),
        };
        let units = path.data().bounds();
        let data = path.data().clone().transform(to_device)?;
        let bounds = data.bounds();
        Some(Self {
            dot: (units.width().max(units.height()) <= DOT).then(|| Dot {
                centre: Point::from_xy(
                    (bounds.left() + bounds.right()) / 2.0,
                    (bounds.top() + bounds.bottom()) / 2.0,
                ),
                width: bounds.width(),
                height: bounds.height(),
                column: None,
            }),
            segments: data.segments().collect(),
            fill: path.fill().map(|f| (f.opacity().get(), f.rule())),
            stroke,
        })
    }

    /// Every vertical edge (`.0`) and horizontal edge (`.1`):
    /// an end of a segment whose tangent there runs along the other axis, or a dot's centre.
    fn edges(&self) -> (Edges, Edges) {
        let width = self.stroke.as_ref().map_or(0.0, |s| s.width);
        // A dot snaps as one blob, so its parity is that of its inked size, not the stroke's.
        if let Some(dot) = self.dot {
            let inked = |size: f32| (size + width).round();
            return (
                vec![(dot.centre.x, inked(dot.width))],
                vec![(dot.centre.y, inked(dot.height))],
            );
        }
        let (mut xs, mut ys) = (Vec::new(), Vec::new());
        let mut tangent = |at: Point, toward: Point| {
            let (dx, dy) = ((toward.x - at.x).abs(), (toward.y - at.y).abs());
            if dx < SAME && dy > SAME {
                xs.push((at.x, width));
            }
            if dy < SAME && dx > SAME {
                ys.push((at.y, width));
            }
        };
        let (mut start, mut from) = (Point::zero(), Point::zero());
        for segment in &self.segments {
            let (first, last, to) = match *segment {
                PathSegment::MoveTo(p) => {
                    (start, from) = (p, p);
                    continue;
                }
                PathSegment::LineTo(p) => (p, from, p),
                PathSegment::QuadTo(c, p) => (c, c, p),
                PathSegment::CubicTo(a, b, p) => (a, b, p),
                PathSegment::Close => (start, from, start),
            };
            tangent(from, first);
            tangent(to, last);
            from = to;
        }
        (xs, ys)
    }

    fn write(&self, x: &Axis, y: &Axis, out: &mut String) {
        let at = |p: Point| {
            let (to_x, to_y) = match self.dot {
                Some(Dot {
                    centre: c, column, ..
                }) => (
                    p.x + column.unwrap_or_else(|| x.map(c.x)) - c.x,
                    p.y + y.map(c.y) - c.y,
                ),
                None => (x.map(p.x), y.map(p.y)),
            };
            format!("{to_x:.3} {to_y:.3}")
        };
        out.push_str("<path d=\"");
        for segment in &self.segments {
            let _ = match *segment {
                PathSegment::MoveTo(p) => write!(out, "M{}", at(p)),
                PathSegment::LineTo(p) => write!(out, "L{}", at(p)),
                PathSegment::QuadTo(c, p) => write!(out, "Q{} {}", at(c), at(p)),
                PathSegment::CubicTo(a, b, p) => write!(out, "C{} {} {}", at(a), at(b), at(p)),
                PathSegment::Close => write!(out, "Z"),
            };
        }
        let _ = match self.fill {
            Some((opacity, rule)) => {
                let rule = match rule {
                    FillRule::NonZero => "nonzero",
                    FillRule::EvenOdd => "evenodd",
                };
                write!(out, "\" fill-opacity=\"{opacity}\" fill-rule=\"{rule}\"")
            }
            None => write!(out, "\" fill=\"none\""),
        };
        if let Some(pen) = &self.stroke {
            let cap = match pen.cap {
                LineCap::Butt => "butt",
                LineCap::Round => "round",
                LineCap::Square => "square",
            };
            let join = match pen.join {
                LineJoin::Miter | LineJoin::MiterClip => "miter",
                LineJoin::Round => "round",
                LineJoin::Bevel => "bevel",
            };
            let _ = write!(
                out,
                " stroke=\"#000\" stroke-width=\"{:.3}\" stroke-opacity=\"{}\" \
                 stroke-linecap=\"{cap}\" stroke-linejoin=\"{join}\" stroke-miterlimit=\"{}\"",
                pen.width, pen.opacity, pen.miter
            );
        }
        out.push_str("/>");
    }
}

/// Every path under `group`; `None` for anything a plain path list can't redraw.
fn shapes(group: &usvg::Group, scale: f32, out: &mut Vec<Shape>) -> Option<()> {
    if group.opacity().get() < 1.0 || group.clip_path().is_some() || group.mask().is_some() {
        return None;
    }
    group.children().iter().try_for_each(|node| match node {
        Node::Group(inner) => shapes(inner, scale, out),
        Node::Path(path) if path.is_visible() => {
            out.push(Shape::of(path, scale)?);
            Some(())
        }
        Node::Path(_) => Some(()),
        Node::Image(_) | Node::Text(_) => None,
    })
}

/// `svg`, a square one-colour glyph, redrawn for a `side` device-pixel square. `None` leaves the
/// caller with the original.
pub fn hint(svg: &[u8], side: u32) -> Option<Vec<u8>> {
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).ok()?;
    let side_f = side as f32;
    let mut found = Vec::new();
    shapes(tree.root(), side_f / tree.size().width(), &mut found)?;
    let (xs, ys): (Vec<_>, Vec<_>) = found.iter().map(Shape::edges).unzip();
    let x = Axis::new(xs.concat(), side_f);
    even(&mut found, &x);
    let y = Axis::new(ys.concat(), side_f);
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{side}\" height=\"{side}\" \
         viewBox=\"0 0 {side} {side}\">"
    );
    for shape in &found {
        shape.write(&x, &y, &mut out);
    }
    out.push_str("</svg>");
    Some(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icon::{svg_data, Key, Size};

    fn hinted(key: Key, size: Size, side: u32) -> String {
        String::from_utf8(hint(svg_data(key, size), side).unwrap()).unwrap()
    }

    #[test]
    fn a_thin_stroke_becomes_one_pixel_on_pixel_centres() {
        let plus = hinted(Key::Add, Size::Sm, 14);
        assert!(plus.contains("M3.417 7.500L11.583 7.500"), "{plus}");
        assert!(plus.contains("M7.500 3.417L7.500 11.583"), "{plus}");
        assert!(plus.contains("stroke-width=\"1.000\""), "{plus}");
    }

    #[test]
    fn a_two_pixel_stroke_sits_on_pixel_boundaries() {
        let plus = hinted(Key::Add, Size::Sm, 28);
        assert!(plus.contains("L22.167 14.000"), "{plus}");
        assert!(plus.contains("stroke-width=\"2.000\""), "{plus}");
    }

    #[test]
    fn mirrored_edges_stay_mirrored_about_the_snapped_centre() {
        for side in 10..80 {
            let (left, right) = (side as f32 / 12.0, side as f32 * 11.0 / 12.0);
            let width = pen(1.5 * side as f32 / 24.0);
            let centre = snap(side as f32 / 2.0, width, side as f32);
            let (a, b) = (
                snap(left, width, side as f32),
                snap(right, width, side as f32),
            );
            assert!(
                ((centre - a) - (b - centre)).abs() < SAME,
                "{side}: {a} {centre} {b}"
            );
            assert!(((a - width / 2.0) - (a - width / 2.0).round()).abs() < SAME);
        }
    }

    #[test]
    fn a_two_pixel_dot_fills_whole_pixels() {
        let more = hinted(Key::More, Size::Sm, 14);
        assert_eq!(more.matches("<path d=\"M").count(), 3, "{more}");
        assert!(more.contains("M7.583 7.000"), "{more}");
    }

    #[test]
    fn the_keyboards_keys_are_evenly_spaced() {
        let keyboard = hinted(Key::Keyboard, Size::Sm, 14);
        for x in [4.5, 5.5, 6.5, 7.5, 8.5, 9.5, 10.5] {
            // Each dot is a 0.006px dash centred on a pixel.
            assert!(
                keyboard.contains(&format!("M{:.3} ", x - 0.003)),
                "{x}: {keyboard}"
            );
        }
    }

    #[test]
    fn pens_are_never_thinner_than_a_pixel() {
        assert_eq!(pen(0.875), 1.0);
        assert_eq!(pen(1.125), 1.0);
        assert_eq!(pen(1.75), 2.0);
        assert_eq!(pen(1.5), 1.5);
    }
}
