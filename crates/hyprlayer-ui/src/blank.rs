use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Background, Bounds, Context, Corners, DevicePixels, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, RenderImage, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, SvgSize, Task, Window, canvas, div,
    fill, linear_color_stop, linear_gradient, point, px, size,
};

use crate::scale::zpx;
use crate::theme::{Tokens, tokens};
use crate::track::tracked;

const INK: &str = "#000";
const ACCENT: &str = "#f00";
const INK_STRENGTH: f32 = 0.34;
const DRAWN_AT: (f32, f32) = (2352.0, 1568.0);

const MARGIN: f32 = 96.0;
const MIN_MARGIN: f32 = 24.0;
const CLEAR_OF_COPY: f32 = 24.0;
const CUT_OFF_TOP: f32 = 0.15;

#[derive(Clone, Copy, Debug)]
pub struct Drawing {
    svg: &'static str,
    view_box: [f32; 4],
    solid: f32,
    clear: f32,
    fade_moves_past: f32,
}

pub const TRAIN: Drawing = Drawing {
    svg: include_str!("../assets/art/train.svg"),
    view_box: [914.0, 484.0, 1438.0, 766.0],
    solid: 0.30,
    clear: 0.48,
    fade_moves_past: 0.45,
};
pub const STATION: Drawing = Drawing {
    svg: include_str!("../assets/art/station.svg"),
    view_box: [700.0, 0.0, 1652.0, 1568.0],
    solid: 0.30,
    clear: 0.48,
    fade_moves_past: 0.0,
};
pub const TRACKS: Drawing = Drawing {
    svg: include_str!("../assets/art/tracks.svg"),
    view_box: [890.0, 0.0, 1462.0, 1568.0],
    solid: 0.38,
    clear: 0.66,
    fade_moves_past: 0.0,
};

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

    fn bounds(&self, pane: Bounds<Pixels>) -> Bounds<Pixels> {
        let scale = pane.size.width / DRAWN_AT.0;
        let [x, y, w, h] = self.view_box;
        Bounds::new(
            point(
                pane.left() + scale * x,
                pane.bottom() - scale * (DRAWN_AT.1 - y),
            ),
            size(scale * w, scale * h),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    width: i32,
    height: i32,
    ink: [u8; 3],
    accent: [u8; 3],
}

impl Key {
    fn new(bounds: Bounds<Pixels>, strength: f32, t: &Tokens, window: &Window) -> Self {
        let scale = window.scale_factor();
        let side = |v: Pixels| (f32::from(v) * scale).round() as i32;
        let over = |c: Hsla, p: f32| {
            let (c, s) = (c.to_rgb(), t.surface.to_rgb());
            [(c.r, s.r), (c.g, s.g), (c.b, s.b)]
                .map(|(c, s)| ((c * p + s * (1.0 - p)) * 255.0).round() as u8)
        };
        Self {
            width: side(bounds.size.width),
            height: side(bounds.size.height),
            ink: over(t.ink, INK_STRENGTH * strength),
            accent: over(t.art_accent(), strength),
        }
    }
}

#[derive(Default)]
struct Raster {
    image: Option<Arc<RenderImage>>,
    wanted: Option<Key>,
    stale: Vec<Arc<RenderImage>>,
    task: Option<Task<()>>,
}

impl Raster {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.on_release_in(window, |this, window, _| {
            for image in this.stale.drain(..).chain(this.image.take()) {
                let _ = window.drop_image(image);
            }
        })
        .detach();
        Self::default()
    }

    fn draw(&mut self, drawing: Drawing, key: Key, cx: &mut Context<Self>) {
        if self.wanted == Some(key) {
            return;
        }
        self.wanted = Some(key);
        let renderer = cx.svg_renderer();
        let hex = |[r, g, b]: [u8; 3]| format!("#{r:02x}{g:02x}{b:02x}");
        let svg = drawing
            .svg
            .replace(INK, &hex(key.ink))
            .replace(ACCENT, &hex(key.accent));
        let raster = cx.background_spawn(async move {
            let parsed = renderer.parse_svg(svg.as_bytes()).ok()?;
            let at = size(DevicePixels(key.width), DevicePixels(key.height));
            renderer.render_parsed(&parsed, SvgSize::ExactSize(at)).ok()
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let Some(image) = raster.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.stale.extend(this.image.replace(image));
                cx.notify();
            });
        }));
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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let Self {
            id,
            drawing,
            width,
            copy,
        } = self;
        let raster =
            window.use_keyed_state(SharedString::from(format!("{id}-raster")), cx, Raster::new);
        let beside = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let art = {
            let beside = beside.clone();
            canvas(
                |_, _, _| (),
                move |pane, _, window, cx| {
                    let Some(copy) = beside.get() else { return };
                    paint(drawing, &raster, pane, copy, &t, window, cx);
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
    raster: &gpui::Entity<Raster>,
    pane: Bounds<Pixels>,
    copy: Bounds<Pixels>,
    t: &Tokens,
    window: &mut Window,
    cx: &mut App,
) {
    let stale = raster.update(cx, |r, _| std::mem::take(&mut r.stale));
    for image in stale {
        let _ = window.drop_image(image);
    }
    let clear_of_copy = copy.right() + px(CLEAR_OF_COPY);
    let Some(fade) = drawing.fade((clear_of_copy - pane.left()) / pane.size.width) else {
        return;
    };
    // WHY: rasterized at the device pixels it covers, so the hairlines are not resampled.
    let bounds = window.pixel_snap_bounds(drawing.bounds(pane));
    let key = Key::new(bounds, fade.strength, t, window);
    if key.width <= 0 || key.height <= 0 {
        return;
    }
    if let Some(image) = raster.read(cx).image.clone() {
        let _ = window.paint_image(bounds, bounds, Corners::default(), image, 0, false);
    }
    if raster.read(cx).wanted != Some(key) {
        let raster = raster.clone();
        cx.defer(move |cx| raster.update(cx, |r, cx| r.draw(drawing, key, cx)));
    }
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
    let drawn = pane.size.width * (DRAWN_AT.1 / DRAWN_AT.0);
    let top = pane.bottom() - drawn;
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
