use std::cell::Cell;
use std::rc::Rc;
use std::sync::LazyLock;

use gpui::{
    AnyElement, App, Background, Bounds, ContentMask, Hsla, InteractiveElement as _, IntoElement,
    LineCap, LineJoin, ParentElement as _, Path, PathBuilder, PathStyle, Pixels, RenderOnce,
    StatefulInteractiveElement as _, StrokeOptions, Styled as _, Window, canvas, div, fill,
    linear_color_stop, linear_gradient, point, px,
};
use usvg::tiny_skia_path::{PathSegment, Point};

use crate::scale::zpx;
use crate::theme::{Tokens, tokens};
use crate::track::tracked;

const ACCENT: &str = "accent";
const INK_STRENGTH: f32 = 0.34;
const DRAWN_AT: (f32, f32) = (2352.0, 1568.0);

const MARGIN: f32 = 96.0;
const MIN_MARGIN: f32 = 24.0;
const CLEAR_OF_COPY: f32 = 24.0;
const CUT_OFF_TOP: f32 = 0.15;

#[derive(Clone, Copy)]
pub struct Drawing {
    lines: &'static LazyLock<Vec<usvg::Path>>,
    solid: f32,
    clear: f32,
    fade_moves_past: f32,
}

macro_rules! lines {
    ($file:literal) => {{
        static LINES: LazyLock<Vec<usvg::Path>> =
            LazyLock::new(|| lines(include_str!(concat!("../assets/art/", $file))));
        &LINES
    }};
}

pub static TRAIN: Drawing = Drawing {
    lines: lines!("train.svg"),
    solid: 0.30,
    clear: 0.48,
    fade_moves_past: 0.50,
};
pub static STATION: Drawing = Drawing {
    lines: lines!("station.svg"),
    solid: 0.30,
    clear: 0.48,
    fade_moves_past: 0.0,
};
pub static TRACKS: Drawing = Drawing {
    lines: lines!("tracks.svg"),
    solid: 0.38,
    clear: 0.66,
    fade_moves_past: 0.0,
};

fn lines(svg: &str) -> Vec<usvg::Path> {
    fn paths(group: &usvg::Group) -> Vec<usvg::Path> {
        group
            .children()
            .iter()
            .flat_map(|node| match node {
                usvg::Node::Group(group) => paths(group),
                usvg::Node::Path(path) => vec![path.as_ref().clone()],
                _ => Vec::new(),
            })
            .collect()
    }
    usvg::Tree::from_str(svg, &usvg::Options::default())
        .map(|tree| paths(tree.root()))
        .unwrap_or_default()
}

fn outline(line: &usvg::Path, origin: gpui::Point<Pixels>, scale: f32) -> Option<Path> {
    let at = |p: Point| origin + point(px(p.x * scale), px(p.y * scale));
    let style = line.stroke().map(|stroke| {
        PathStyle::Stroke(StrokeOptions {
            line_width: stroke.width().get() * scale,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        })
    });
    let mut path = PathBuilder::default();
    if let Some(style) = style {
        path = path.with_style(style);
    }
    for segment in line.data().segments() {
        match segment {
            PathSegment::MoveTo(to) => path.move_to(at(to)),
            PathSegment::LineTo(to) => path.line_to(at(to)),
            PathSegment::QuadTo(ctrl, to) => path.curve_to(at(to), at(ctrl)),
            PathSegment::CubicTo(a, b, to) => path.cubic_bezier_to(at(to), at(a), at(b)),
            PathSegment::Close => path.close(),
        }
    }
    path.build().ok()
}

#[derive(Clone, Copy, Debug)]
struct Fade {
    solid: f32,
    clear: f32,
    strength: f32,
}

impl Drawing {
    fn fade(&self, edge: f32) -> Option<Fade> {
        const MOVE_BACK: f32 = 4.0;
        const FAINT: f32 = 0.62;
        const GONE: f32 = 0.74;
        let moved = self.solid + MOVE_BACK * (edge - self.fade_moves_past).max(0.0);
        let solid = moved.min(edge.max(self.solid));
        let strength = ((GONE - edge) / (GONE - FAINT)).min(1.0);
        (strength > 0.0).then_some(Fade {
            solid,
            clear: solid + self.clear - self.solid,
            strength,
        })
    }
}

#[derive(IntoElement)]
pub struct Blank {
    id: &'static str,
    drawing: Drawing,
    width: f32,
    copy: AnyElement,
}

impl Blank {
    pub fn new(id: &'static str, drawing: Drawing, copy: impl IntoElement) -> Self {
        Self {
            id,
            drawing,
            width: 520.0,
            copy: copy.into_any_element(),
        }
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }
}

impl RenderOnce for Blank {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let Self {
            id,
            drawing,
            width,
            copy,
        } = self;
        let beside = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let art = {
            let beside = beside.clone();
            canvas(
                |_, _, _| (),
                move |pane, _, window, cx| {
                    let Some(copy) = beside.get() else { return };
                    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
                    crate::theme::note_first_run_art(t.ink, cx);
                    #[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
                    let _ = cx;
                    paint(drawing, pane, copy, &t, window);
                },
            )
            .size_full()
        };
        let mut margin = div().w(px(MARGIN)).min_w(px(MIN_MARGIN)).h_full();
        margin.style().flex_shrink = Some(1000.0);
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(t.surface)
            .child(tracked(
                format!("{id}-art"),
                div().absolute().inset_0().child(art),
            ))
            .child(
                div()
                    .id(id)
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex_none()
                            .my_auto()
                            .w_full()
                            .py(zpx(20.0))
                            .pr(px(MIN_MARGIN))
                            .flex()
                            .on_children_prepainted(move |children, _, _| {
                                beside.set(children.last().copied());
                            })
                            .child(margin)
                            .child(div().w(zpx(width)).min_w_0().flex_shrink(1.0).child(copy)),
                    ),
            )
    }
}

fn paint(
    drawing: Drawing,
    pane: Bounds<Pixels>,
    copy: Bounds<Pixels>,
    t: &Tokens,
    window: &mut Window,
) {
    let clear_of_copy = copy.right() + px(CLEAR_OF_COPY);
    let Some(fade) = drawing.fade((clear_of_copy - pane.left()) / pane.size.width) else {
        return;
    };
    let scale = f32::from(pane.size.width) / DRAWN_AT.0;
    let drawn = px(DRAWN_AT.1 * scale);
    let top = pane.bottom() - drawn;
    let over_surface = |c: Hsla, strength: f32| t.surface.blend(c.opacity(strength));
    let ink = over_surface(t.ink, INK_STRENGTH * fade.strength);
    let accent = over_surface(t.art_accent(), fade.strength);
    let mask = ContentMask {
        bounds: Bounds::from_corners(point(pane.left(), top), pane.bottom_right()),
    };
    window.with_content_mask(Some(mask), |window| {
        for line in drawing.lines.iter() {
            let color = if line.id() == ACCENT { accent } else { ink };
            if let Some(path) = outline(line, point(pane.left(), top), scale) {
                window.paint_path(path, color);
            }
        }
    });
    let across = |part: f32| pane.left() + pane.size.width * part;
    for (from, to) in [
        (across(fade.solid), across(fade.clear)),
        (clear_of_copy, clear_of_copy + px(CLEAR_OF_COPY)),
    ] {
        let band = |left, right| {
            Bounds::from_corners(point(left, pane.top()), point(right, pane.bottom()))
        };
        window.paint_quad(fill(band(pane.left(), from), t.surface));
        window.paint_quad(fill(band(from, to), fade_out(90.0, t.surface)));
    }
    if top > pane.top() {
        window.paint_quad(fill(
            Bounds::from_corners(
                point(pane.left(), top),
                point(pane.right(), top + drawn * CUT_OFF_TOP),
            ),
            fade_out(180.0, t.surface),
        ));
    }
}

fn fade_out(angle: f32, surface: Hsla) -> Background {
    linear_gradient(
        angle,
        linear_color_stop(surface, 0.0),
        linear_color_stop(surface.opacity(0.0), 1.0),
    )
}
