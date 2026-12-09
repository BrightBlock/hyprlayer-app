//! `KnowledgeGraph.tsx`: the nebula backdrop, the docs with their glow, the hub's pulse and hover
//! labels, then hover, drag, pan, wheel zoom and a click that opens the doc. The layout runs once
//! per graph on the background executor. Frames come only from input, a new graph, the 160 ms hover
//! fade and the hub's `kg-pulse`, which rests after ten seconds without input or in an inactive
//! window (Tauri's runs for as long as the window is active).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui::{
    canvas, fill, font, linear_color_stop, linear_gradient, point, quad, size, App, Background,
    BorderStyle, Bounds, BoxShadow, ContentMask, Context, Corners, CursorStyle, DispatchPhase,
    Edges, Hitbox, HitboxBehavior, Hsla, IntoElement, MouseButton, MouseDownEvent, MouseExitEvent,
    MouseMoveEvent, MouseUpEvent, Path, PathBuilder, Pixels, Render, RenderImage, Rgba,
    ScrollEvent, SharedString, Styled as _, Subscription, Task, TextAlign, TextRun, WeakEntity,
    Window,
};
use hyprlayer_ui::fonts::SANS;
use hyprlayer_ui::theme::{tokens, Nebula, Tokens};
use hyprlayer_ui::track;
use serde_json::{json, Value};

use super::graph::{self, clamp_to_stage, control, Fit, Layout, Point, Tone, View};
use super::model::Graph;
use crate::idle;
use crate::navigation::Navigation;

const FADE: Duration = Duration::from_millis(160);
const PULSE: Duration = Duration::from_millis(2800);
/// The hub's pulse frames, capped as layer 1's dots are.
const PULSE_FPS: f32 = 30.0;
/// WebKit's pixels per wheel line.
const WHEEL_LINE: f32 = 40.0;
/// `kgf-bg` reaches the surface at 0.42: the ellipse it paints, in stage units.
const BACKDROP: [f64; 4] = [153.6, 0.0, 960.0, 537.6];
const BACKDROP_PX: (u32, u32) = (512, 342);
const BACKDROP_MARGIN: u32 = 2;
/// The grain rect's filter region (the rect plus 10% each side), in stage units.
const GRAIN: [f64; 4] = [-384.0, -256.0, 1344.0, 896.0];
const GRAIN_TILE: u32 = 256;

enum Gesture {
    Idle,
    /// The last stage point the pan moved to.
    Pan(Point),
    Drag {
        node: usize,
        moved: bool,
    },
}

/// Each node's then each edge's opacity when the hover last changed.
struct Fade {
    from: Vec<f64>,
    start: Instant,
}

#[derive(Clone, Copy)]
enum Ring {
    /// Reduced motion: `kg-pulse` is off and the ring sits at 0.3.
    Still,
    /// Through the 2.8 s loop.
    Phase(f64),
}

/// When the ring rests: at the end of the loop running as input or focus stopped, where it has
/// faded out, so stopping never snaps. A loop that starts after that still runs once.
fn rests_at(origin: Instant, last_input: Instant, blurred: Option<Instant>) -> Instant {
    let idle = last_input + idle::AFTER;
    let quiet = blurred.map_or(idle, |at| at.min(idle));
    let loops = quiet.saturating_duration_since(origin).as_nanos() / PULSE.as_nanos() + 1;
    origin + PULSE * u32::try_from(loops).unwrap_or(u32::MAX)
}

pub struct KnowledgeGraph {
    nav: WeakEntity<Navigation>,
    graph: Graph,
    layout: Option<Arc<Layout>>,
    overrides: HashMap<usize, Point>,
    view: View,
    hovered: Option<usize>,
    gesture: Gesture,
    fade: Option<Fade>,
    pulse_origin: Instant,
    /// The hub the pulse runs under; Tauri keys `kg-pulse` to it, so another hub restarts it.
    pulse_hub: Option<String>,
    /// When this view was made; the dump measures `pulse_origin` from it.
    born: Instant,
    last_input: Instant,
    /// Since when the window has been inactive.
    blurred: Option<Instant>,
    /// Frames the pulse asked for, so a test can tell them from the slow clock's.
    pulses: u64,
    /// What the last frame did with the pulse: `running`, `paused` or `still`.
    pulse_state: &'static str,
    /// The strongest alpha of any edge stop as last stroked, for the dump.
    edge_peak: Rc<Cell<f32>>,
    strokes: Rc<RefCell<Option<Strokes>>>,
    opened: Option<String>,
    backdrop: Option<([Hsla; 3], Arc<RenderImage>)>,
    backdrop_pending: Option<([Hsla; 3], Task<()>)>,
    stale_backdrops: Vec<Arc<RenderImage>>,
    _layout: Task<()>,
    _pulse: Option<Task<()>>,
    _activation: Subscription,
    _keys: Option<Subscription>,
    #[cfg(test)]
    wakes: usize,
    #[cfg(test)]
    key_installs: usize,
}

impl KnowledgeGraph {
    pub fn new(
        nav: WeakEntity<Navigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.activation(window.is_window_active(), cx)
        });
        let mut this = Self {
            nav,
            graph: Graph::default(),
            layout: None,
            overrides: HashMap::new(),
            view: View::default(),
            hovered: None,
            gesture: Gesture::Idle,
            fade: None,
            pulse_origin: cx.background_executor().now(),
            pulse_hub: None,
            born: cx.background_executor().now(),
            last_input: cx.background_executor().now(),
            blurred: None,
            pulses: 0,
            edge_peak: Rc::default(),
            strokes: Rc::default(),
            pulse_state: "paused",
            opened: None,
            backdrop: None,
            backdrop_pending: None,
            stale_backdrops: Vec::new(),
            _layout: Task::ready(()),
            _pulse: None,
            _activation: activation,
            _keys: None,
            #[cfg(test)]
            wakes: 0,
            #[cfg(test)]
            key_installs: 0,
        };
        this.set_active(true, cx);
        this
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active {
            if self._keys.is_none() {
                #[cfg(test)]
                {
                    self.key_installs += 1;
                }
                let this = cx.weak_entity();
                let nav = self.nav.clone();
                self._keys = Some(cx.intercept_keystrokes(move |_, window, cx| {
                    let on_home = nav
                        .upgrade()
                        .is_none_or(|n| n.read(cx).route == crate::navigation::Route::Home);
                    if window.is_window_active() && on_home {
                        let _ = this.update(cx, |k, cx| k.wake(cx));
                    }
                }));
            }
        } else {
            self._keys = None;
            self._pulse = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn keys_installed(&self) -> bool {
        self._keys.is_some()
    }

    #[cfg(test)]
    pub(crate) fn key_install_count(&self) -> usize {
        self.key_installs
    }

    #[cfg(test)]
    pub(crate) fn wake_count(&self) -> usize {
        self.wakes
    }

    fn ensure_grain(&self, cx: &mut Context<Self>) {
        if GRAIN_IMAGE.get().is_some() || GRAIN_STARTED.swap(true, Ordering::AcqRel) {
            return;
        }
        let built = cx.background_executor().spawn(async move { grain_image() });
        cx.spawn(async move |this, cx| {
            let image = built.await;
            let _ = GRAIN_IMAGE.set(image);
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// A new graph lays out afresh and resets drags, pan and zoom; the same graph changes nothing.
    pub fn set_graph(&mut self, graph: Graph, cx: &mut Context<Self>) {
        if graph == self.graph {
            return;
        }
        self.graph = graph.clone();
        self.layout = None;
        self.overrides.clear();
        self.view = View::default();
        self.hovered = None;
        self.gesture = Gesture::Idle;
        self.fade = None;
        let full = graph;
        self._layout = cx.spawn(async move |this, cx| {
            let layout = cx
                .background_executor()
                .spawn(async move { graph::lay_out(&full) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let hub = layout.hub.map(|i| layout.nodes[i].id.clone());
                if hub != this.pulse_hub {
                    this.pulse_origin = cx.background_executor().now();
                    this.pulse_hub = hub;
                }
                this.layout = Some(Arc::new(layout));
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Coming back to Home remounts Tauri's graph: the same layout, without drags, pan or zoom.
    pub fn remount(&mut self, cx: &mut Context<Self>) {
        self.overrides.clear();
        self.view = View::default();
        self.hovered = None;
        self.gesture = Gesture::Idle;
        self.fade = None;
        self.pulse_origin = cx.background_executor().now();
        self.last_input = self.pulse_origin;
    }

    fn at(&self, layout: &Layout, node: usize) -> Point {
        self.overrides
            .get(&node)
            .copied()
            .unwrap_or(layout.nodes[node].at)
    }

    /// Every node's then every edge's opacity, part way through the fade if one runs.
    fn opacities(&self, now: Instant) -> Vec<f64> {
        let Some(layout) = &self.layout else {
            return Vec::new();
        };
        let targets = (0..layout.nodes.len())
            .map(|i| layout.node_opacity(i, self.hovered))
            .chain((0..layout.edges.len()).map(|i| layout.edge_opacity(i, self.hovered)));
        let total = layout.nodes.len() + layout.edges.len();
        match &self.fade {
            Some(fade) if fade.from.len() == total => {
                let p = ease(
                    now.saturating_duration_since(fade.start).as_secs_f64() / FADE.as_secs_f64(),
                );
                targets
                    .zip(&fade.from)
                    .map(|(to, from)| from + (to - from) * p)
                    .collect()
            }
            _ => targets.collect(),
        }
    }

    fn hover(&mut self, node: Option<usize>, cx: &mut Context<Self>) {
        if node == self.hovered {
            return;
        }
        let now = cx.background_executor().now();
        self.fade = Some(Fade {
            from: self.opacities(now),
            start: now,
        });
        self.hovered = node;
        cx.notify();
    }

    fn press(&mut self, stage: Point, hit: Option<usize>, clicks: usize, cx: &mut Context<Self>) {
        self.gesture = match hit {
            Some(node) => Gesture::Drag { node, moved: false },
            None => {
                if clicks == 2 && self.view != View::default() {
                    self.view = View::default();
                    cx.notify();
                }
                Gesture::Pan(stage)
            }
        };
    }

    fn moved(&mut self, stage: Point, hit: Option<usize>, pressed: bool, cx: &mut Context<Self>) {
        match self.gesture {
            Gesture::Drag { node, .. } if pressed => {
                let g = clamp_to_stage(self.view.to_graph(stage));
                self.overrides.insert(node, g);
                self.gesture = Gesture::Drag { node, moved: true };
                cx.notify();
            }
            Gesture::Pan(from) if pressed => {
                self.view.tx += stage.x - from.x;
                self.view.ty += stage.y - from.y;
                self.gesture = Gesture::Pan(stage);
                cx.notify();
            }
            // The button came up outside the window.
            Gesture::Drag { .. } | Gesture::Pan(_) => {
                self.gesture = Gesture::Idle;
                self.hover(hit, cx);
            }
            Gesture::Idle => self.hover(hit, cx),
        }
    }

    fn release(&mut self, hit: Option<usize>, cx: &mut Context<Self>) {
        if let Gesture::Drag { node, moved: false } =
            std::mem::replace(&mut self.gesture, Gesture::Idle)
        {
            self.open(node, cx);
        }
        self.hover(hit, cx);
    }

    fn wheel(&mut self, stage: Point, delta_y: f64, cx: &mut Context<Self>) {
        let view = self.view.zoomed(stage, delta_y);
        if view != self.view {
            self.view = view;
            cx.notify();
        }
    }

    fn open(&mut self, node: usize, cx: &mut Context<Self>) {
        let Some(id) = self.layout.as_ref().map(|l| l.nodes[node].id.clone()) else {
            return;
        };
        self.opened = Some(id.clone());
        let _ = self.nav.update(cx, |nav, cx| super::open_doc(nav, &id, cx));
    }

    /// Tauri drops a drag on blur. Coming back counts as input.
    fn activation(&mut self, active: bool, cx: &mut Context<Self>) {
        if active {
            self.wake(cx);
            self.blurred = None;
        } else {
            self.gesture = Gesture::Idle;
            self.blurred = Some(cx.background_executor().now());
        }
        cx.notify();
    }

    fn pulsing(&self, now: Instant) -> bool {
        now < rests_at(self.pulse_origin, self.last_input, self.blurred)
    }

    /// Input keeps a running pulse going as it is, and starts a resting one on a new loop.
    fn wake(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.wakes += 1;
        }
        let now = cx.background_executor().now();
        if !self.pulsing(now) {
            self.pulse_origin = now;
            cx.notify();
        }
        self.last_input = now;
    }

    fn phase(&self, now: Instant) -> f64 {
        (now.saturating_duration_since(self.pulse_origin)
            .as_secs_f64()
            / PULSE.as_secs_f64())
        .fract()
    }

    /// The hub ring this frame, if one shows, scheduling the pulse's next frame while it runs.
    fn ring(&mut self, window: &Window, now: Instant, cx: &mut Context<Self>) -> Option<Ring> {
        self.layout.as_ref()?.hub?;
        if cx.reduce_motion() {
            self.pulse_state = "still";
            return Some(Ring::Still);
        }
        if !window.is_window_active() {
            self.blurred.get_or_insert(now);
        }
        if !self.pulsing(now) {
            self.pulse_state = "paused";
            return None;
        }
        self.pulse_state = "running";
        if self._pulse.is_none() {
            self._pulse = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs_f32(1.0 / PULSE_FPS))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this._pulse = None;
                    this.pulses += 1;
                    cx.notify();
                });
            }));
        }
        Some(Ring::Phase(self.phase(now)))
    }

    /// `kgf-bg` for this theme, generated off the UI thread and cached per theme palette.
    fn backdrop(
        &mut self,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        for old in self.stale_backdrops.drain(..) {
            let _ = window.drop_image(old);
        }
        let key = [t.nebula.bg_0, t.nebula.bg_1, t.surface];
        if let Some((k, image)) = &self.backdrop {
            if *k == key {
                return Some(image.clone());
            }
        }
        if self
            .backdrop_pending
            .as_ref()
            .is_none_or(|(k, _)| *k != key)
        {
            let built = cx
                .background_executor()
                .spawn(async move { Arc::new(backdrop_image(key)) });
            let task = cx.spawn(async move |this, cx| {
                let image = built.await;
                let _ = this.update(cx, |this, cx| {
                    this.backdrop_pending = None;
                    if let Some((_, old)) = this.backdrop.replace((key, image)) {
                        this.stale_backdrops.push(old);
                    }
                    cx.notify();
                });
            });
            self.backdrop_pending = Some((key, task));
        }
        self.backdrop.as_ref().map(|(_, image)| image.clone())
    }

    pub fn dump(&self) -> Value {
        let layout = self.layout.as_deref();
        let id = |i: Option<usize>| i.zip(layout).map(|(i, l)| l.nodes[i].id.clone());
        json!({
            "laidOut": layout.is_some(),
            "nodes": layout.map_or(0, |l| l.nodes.len()),
            "edges": layout.map_or(0, |l| l.edges.len()),
            "glow": layout.map_or(0, |l| l.nodes.iter().filter(|n| n.glow).count()),
            "hub": id(layout.and_then(|l| l.hub)),
            "hovered": id(self.hovered),
            "dragged": self.overrides.len(),
            "view": { "scale": self.view.scale, "tx": self.view.tx, "ty": self.view.ty },
            "pulse": layout.and_then(|l| l.hub).map(|_| self.pulse_state),
            "pulses": self.pulses,
            "pulseOrigin": self.pulse_origin.saturating_duration_since(self.born).as_millis() as u64,
            "edgePeak": self.edge_peak.get(),
            "opened": self.opened,
        })
    }
}

/// CSS `ease`, `cubic-bezier(0.25, 0.1, 0.25, 1)`, at progress `t`.
fn ease(t: f64) -> f64 {
    if t >= 1.0 {
        return 1.0;
    }
    let bezier = |p1: f64, p2: f64, u: f64| {
        3.0 * p1 * u * (1.0 - u) * (1.0 - u) + 3.0 * p2 * u * u * (1.0 - u) + u * u * u
    };
    let (lo, hi) = (0..32).fold((0.0, 1.0), |(lo, hi), _| {
        let mid = (lo + hi) / 2.0;
        if bezier(0.25, 0.25, mid) < t {
            (mid, hi)
        } else {
            (lo, mid)
        }
    });
    bezier(0.1, 1.0, (lo + hi) / 2.0)
}

impl Render for KnowledgeGraph {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        if self
            .fade
            .as_ref()
            .is_some_and(|f| now.saturating_duration_since(f.start) >= FADE)
        {
            self.fade = None;
        }
        let alpha = self.opacities(now);
        if self.fade.is_some() {
            window.request_animation_frame();
        }
        let t = tokens(cx);
        self.ensure_grain(cx);
        let ring = self.ring(window, now, cx);
        let backdrop = self.backdrop(&t, window, cx);
        let frame = Frame {
            at: self
                .layout
                .as_ref()
                .map(|l| (0..l.nodes.len()).map(|i| self.at(l, i)).collect())
                .unwrap_or_default(),
            layout: self.layout.clone(),
            view: self.view,
            hovered: self.hovered,
            pointing: self.hovered.is_some() || matches!(self.gesture, Gesture::Drag { .. }),
            alpha,
            ring,
            backdrop,
            t,
            this: cx.weak_entity(),
            edge_peak: self.edge_peak.clone(),
            strokes: self.strokes.clone(),
        };
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| frame.paint(bounds, &hitbox, window, cx),
        )
        .absolute()
        .inset_0()
    }
}

/// Stage units to window pixels for the canvas at `origin`.
#[derive(Clone, Copy)]
struct Geom {
    origin: gpui::Point<Pixels>,
    fit: Fit,
}

impl Geom {
    fn new(bounds: Bounds<Pixels>) -> Self {
        Self {
            origin: bounds.origin,
            fit: Fit::new(
                f64::from(f32::from(bounds.size.width)),
                f64::from(f32::from(bounds.size.height)),
            ),
        }
    }

    fn screen(self, p: Point) -> gpui::Point<Pixels> {
        let b = self.fit.to_box(p);
        point(
            self.origin.x + gpui::px(b.x as f32),
            self.origin.y + gpui::px(b.y as f32),
        )
    }

    fn stage(self, p: gpui::Point<Pixels>) -> Point {
        self.fit.to_stage(Point {
            x: f64::from(f32::from(p.x - self.origin.x)),
            y: f64::from(f32::from(p.y - self.origin.y)),
        })
    }

    fn len(self, stage_units: f64) -> Pixels {
        gpui::px((stage_units * self.fit.s) as f32)
    }
}

/// What a node answers to under the pointer: its hit circle, and its label while shown.
struct Target {
    node: usize,
    centre: gpui::Point<Pixels>,
    radius: Pixels,
    label: Option<Bounds<Pixels>>,
}

/// The topmost node under `p`: later nodes paint over earlier ones, labels over their own node.
fn hit(targets: &[Target], p: gpui::Point<Pixels>) -> Option<usize> {
    targets
        .iter()
        .rev()
        .find(|t| {
            let d = p - t.centre;
            let (dx, dy) = (f32::from(d.x), f32::from(d.y));
            (dx * dx + dy * dy).sqrt() <= f32::from(t.radius)
                || t.label.is_some_and(|l| l.contains(&p))
        })
        .map(|t| t.node)
}

struct Frame {
    layout: Option<Arc<Layout>>,
    at: Vec<Point>,
    view: View,
    hovered: Option<usize>,
    pointing: bool,
    alpha: Vec<f64>,
    ring: Option<Ring>,
    backdrop: Option<Arc<RenderImage>>,
    t: Tokens,
    this: WeakEntity<KnowledgeGraph>,
    edge_peak: Rc<Cell<f32>>,
    strokes: Rc<RefCell<Option<Strokes>>>,
}

/// Everything the edges' paths and colours come from.
#[derive(PartialEq)]
struct StrokeKey {
    layout: Arc<Layout>,
    at: Vec<Point>,
    alpha: Vec<f64>,
    view: View,
    bounds: Bounds<Pixels>,
    inks: [Hsla; 5],
    hues: [Hsla; 5],
}

struct Strokes {
    key: StrokeKey,
    paths: Vec<(Path, Background)>,
}

fn tone(tone: Tone, t: &Tokens) -> Hsla {
    match tone {
        Tone::Research => t.stages.research,
        Tone::Plan => t.stages.plan,
        Tone::Handoff => t.handoff,
        Tone::Ship => t.stages.ship,
        Tone::Commit => t.stages.commit,
        Tone::Nebula(n) => t.nebula.hues[n],
    }
}

/// `color-interpolation: sRGB`, as SVG gradients mix.
fn mix(a: Hsla, b: Hsla, f: f64) -> Hsla {
    let (a, b, f) = (a.to_rgb(), b.to_rgb(), f as f32);
    Rgba {
        r: a.r + (b.r - a.r) * f,
        g: a.g + (b.g - a.g) * f,
        b: a.b + (b.b - a.b) * f,
        a: 1.0,
    }
    .into()
}

/// `kgf-edge`'s colour: nebula 1, 3 at 0.55, then 5.
fn edge_gradient(offset: f64, n: &Nebula) -> Hsla {
    if offset <= 0.55 {
        mix(n.hues[0], n.hues[2], offset / 0.55)
    } else {
        mix(n.hues[2], n.hues[4], (offset - 0.55) / 0.45)
    }
}

impl Frame {
    fn paint(self, bounds: Bounds<Pixels>, hitbox: &Hitbox, window: &mut Window, cx: &mut App) {
        if bounds.size.width <= gpui::px(0.0) || bounds.size.height <= gpui::px(0.0) {
            return;
        }
        let g = Geom::new(bounds);
        let corners = |p: [f64; 4]| {
            Bounds::from_corners(
                g.screen(Point { x: p[0], y: p[1] }),
                g.screen(Point { x: p[2], y: p[3] }),
            )
        };
        let [x0, y0, x1, y1] = BACKDROP;
        let (mx, my) = (
            (x1 - x0) / f64::from(BACKDROP_PX.0) * f64::from(BACKDROP_MARGIN),
            (y1 - y0) / f64::from(BACKDROP_PX.1) * f64::from(BACKDROP_MARGIN),
        );
        // The margin's texels are surface too; clipping them off hides the sampler's edge bleed.
        if let Some(backdrop) = &self.backdrop {
            let _ = window.paint_image(
                corners(BACKDROP),
                corners([x0 - mx, y0 - my, x1 + mx, y1 + my]),
                Corners::default(),
                backdrop.clone(),
                0,
                false,
            );
        }
        let targets = self.layout.as_ref().map_or_else(Vec::new, |layout| {
            self.paint_edges(layout, bounds, window);
            self.paint_nodes(layout, g, window, cx)
        });
        paint_grain(corners(GRAIN), bounds, window);
        window.set_cursor_style(
            if self.pointing {
                CursorStyle::PointingHand
            } else {
                CursorStyle::OpenHand
            },
            hitbox,
        );
        self.listen(g, hitbox, Arc::new(targets), window);
    }

    /// Tessellating the edges is most of a frame, so a frame that only pulses repaints the last.
    fn paint_edges(&self, layout: &Arc<Layout>, bounds: Bounds<Pixels>, window: &mut Window) {
        let t = &self.t;
        let key = StrokeKey {
            layout: layout.clone(),
            at: self.at.clone(),
            alpha: self.alpha[layout.nodes.len()..].to_vec(),
            view: self.view,
            bounds,
            inks: [
                t.stages.research,
                t.stages.plan,
                t.stages.ship,
                t.stages.commit,
                t.handoff,
            ],
            hues: t.nebula.hues,
        };
        let mut kept = self.strokes.borrow_mut();
        let strokes = match &mut *kept {
            Some(strokes) if strokes.key == key => strokes,
            stale => stale.insert(Strokes {
                paths: self.stroke_edges(layout, Geom::new(bounds)),
                key,
            }),
        };
        for (path, ink) in &strokes.paths {
            window.paint_path(path.clone(), *ink);
        }
    }

    fn stroke_edges(&self, layout: &Layout, g: Geom) -> Vec<(Path, Background)> {
        let offset = layout.nodes.len();
        let mut strokes = Vec::with_capacity(layout.edges.len() * EDGE_PIECES as usize);
        self.edge_peak.set(0.0);
        for (i, e) in layout.edges.iter().enumerate() {
            let (a, b) = (self.at[e.a], self.at[e.b]);
            let c = control(a, b, i);
            // The stroke's colour and the vignette's fade at a point on the edge.
            let ink = |p: Point| {
                let color = e.tone.map_or_else(
                    || edge_gradient(graph::edge_offset(p), &self.t.nebula),
                    |t| tone(t, &self.t),
                );
                let alpha = self.alpha[offset + i] * graph::vignette(self.view.to_stage(p));
                color.opacity(alpha as f32)
            };
            let width = g.len(match e.kind {
                super::model::EdgeKind::Ref => 1.1,
                super::model::EdgeKind::Topic => 0.75,
            });
            let screen = |p: Point| g.screen(self.view.to_stage(p));
            // A path takes two gradient stops; pieces stand in for `kgf-vignette`'s per-pixel mask.
            for (t0, t1) in (0..EDGE_PIECES).map(|k| {
                let n = f64::from(EDGE_PIECES);
                (f64::from(k) / n, f64::from(k + 1) / n)
            }) {
                let (p0, p1) = (quad_at(a, c, b, t0), quad_at(a, c, b, t1));
                let (s0, s1, sc) = (screen(p0), screen(p1), screen(sub_control(a, c, b, t0, t1)));
                let mut path = PathBuilder::stroke(width);
                path.move_to(s0);
                path.curve_to(s1, sc);
                if let Ok(path) = path.build() {
                    let (c0, c1) = (ink(p0), ink(p1));
                    self.edge_peak.set(self.edge_peak.get().max(c0.a).max(c1.a));
                    let bounds = curve_bounds(s0, sc, s1).dilate(width / 2.0);
                    strokes.push((path, along(s0, s1, bounds, c0, c1)));
                }
            }
        }
        strokes
    }

    fn paint_nodes(
        &self,
        layout: &Layout,
        g: Geom,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<Target> {
        let scale = self.view.scale;
        layout
            .nodes
            .iter()
            .enumerate()
            .map(|(i, node)| {
                let stage = self.view.to_stage(self.at[i]);
                let centre = g.screen(stage);
                let group = self.alpha[i] * graph::vignette(stage);
                let color = tone(node.tone, &self.t);
                let r = node.radius * scale;
                if node.glow {
                    paint_glow(
                        centre,
                        g.len(r * 2.2),
                        g.len(6.0 * scale),
                        color.opacity((0.35 * group) as f32),
                        window,
                    );
                }
                if layout.hub == Some(i) {
                    if let Some(ring) = self.ring {
                        let (grow, opacity) = match ring {
                            Ring::Still => (1.0, 0.3),
                            Ring::Phase(p) => (1.0 + 1.4 * p, 0.55 * (1.0 - p)),
                        };
                        let width = g.len(grow);
                        let radius = g.len((r + 4.0) * grow) + width / 2.0;
                        window.paint_quad(quad(
                            Bounds::centered_at(centre, size(radius * 2.0, radius * 2.0)),
                            Corners::all(radius),
                            gpui::transparent_black(),
                            Edges::all(width),
                            color.opacity((opacity * group) as f32),
                            BorderStyle::Solid,
                        ));
                    }
                }
                let dot = g.len(r);
                window.paint_quad(
                    fill(
                        Bounds::centered_at(centre, size(dot * 2.0, dot * 2.0)),
                        color.opacity(group as f32),
                    )
                    .corner_radii(Corners::all(dot)),
                );
                let label = (self.hovered.is_some() && layout.lit(i, self.hovered)).then(|| {
                    self.paint_label(
                        &node.label,
                        point(centre.x + g.len(r + 4.0), centre.y + g.len(3.0)),
                        g,
                        group,
                        window,
                        cx,
                    )
                });
                let reach = g.len((node.radius + 5.0).max(8.0) * scale);
                if track::ENABLED {
                    track::record(
                        SharedString::from(format!("graph:node:{}", node.id)),
                        Bounds::centered_at(centre, size(reach * 2.0, reach * 2.0)),
                        window,
                        cx,
                    );
                }
                Target {
                    node: i,
                    centre,
                    radius: reach,
                    label,
                }
            })
            .collect()
    }

    /// The label at its baseline origin, haloed in `nebula-bg-1` as `paint-order: stroke` draws it,
    /// each glyph faded by the vignette where it sits. Answers the box the pointer can hover.
    fn paint_label(
        &self,
        text: &str,
        baseline: gpui::Point<Pixels>,
        g: Geom,
        group: f64,
        window: &mut Window,
        cx: &mut App,
    ) -> Bounds<Pixels> {
        let size_px = g.len(9.5);
        let text = SharedString::from(text.to_string());
        let run = |len: usize, color: Hsla| TextRun {
            len,
            font: font(SANS),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let system = window.text_system().clone();
        let plain = system.shape_line(text.clone(), size_px, &[run(text.len(), self.t.ink)], None);
        let (ascent, descent, width) = (plain.ascent, plain.descent, plain.width);
        let runs = |color: Hsla| -> Vec<TextRun> {
            text.char_indices()
                .map(|(start, ch)| {
                    let end = start + ch.len_utf8();
                    let x = (plain.x_for_index(start) + plain.x_for_index(end)) / 2.0;
                    let at = g.stage(point(baseline.x + x, baseline.y - size_px * 0.35));
                    let alpha = group * graph::vignette(at);
                    run(end - start, color.opacity(alpha as f32))
                })
                .collect()
        };
        let origin = point(baseline.x, baseline.y - ascent);
        let height = ascent + descent;
        let halo = system.shape_line(text.clone(), size_px, &runs(self.t.nebula.bg_1), None);
        let reach = g.len(1.25);
        let diagonal = reach * std::f32::consts::FRAC_1_SQRT_2;
        for (dx, dy) in [
            (reach, gpui::px(0.0)),
            (-reach, gpui::px(0.0)),
            (gpui::px(0.0), reach),
            (gpui::px(0.0), -reach),
            (diagonal, diagonal),
            (diagonal, -diagonal),
            (-diagonal, diagonal),
            (-diagonal, -diagonal),
        ] {
            let _ = halo.paint(
                origin + point(dx, dy),
                height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        let ink = system.shape_line(text.clone(), size_px, &runs(self.t.ink), None);
        let _ = ink.paint(origin, height, TextAlign::Left, None, window, cx);
        Bounds::new(origin, size(width, height))
    }

    fn listen(self, g: Geom, hitbox: &Hitbox, targets: Arc<Vec<Target>>, window: &mut Window) {
        let this = self.this.clone();
        idle::on_pointer(window, move |cx| {
            let _ = this.update(cx, |k, cx| k.wake(cx));
        });
        let over = {
            let hitbox = hitbox.clone();
            move |p: gpui::Point<Pixels>, window: &Window| hitbox.is_hovered_at(p, window)
        };
        let (this, targets_) = (self.this.clone(), targets.clone());
        let over_ = over.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble
                && e.button == MouseButton::Left
                && over_(e.position, window)
            {
                let found = hit(&targets_, e.position);
                let _ = this.update(cx, |k, cx| {
                    k.press(g.stage(e.position), found, e.click_count, cx)
                });
            }
        });
        let (this, targets_, over_) = (self.this.clone(), targets.clone(), over.clone());
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                let found = over_(e.position, window)
                    .then(|| hit(&targets_, e.position))
                    .flatten();
                let pressed = e.pressed_button == Some(MouseButton::Left);
                let _ = this.update(cx, |k, cx| k.moved(g.stage(e.position), found, pressed, cx));
            }
        });
        let (this, targets_, over_) = (self.this.clone(), targets, over.clone());
        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                let found = over_(e.position, window)
                    .then(|| hit(&targets_, e.position))
                    .flatten();
                let _ = this.update(cx, |k, cx| k.release(found, cx));
            }
        });
        let this = self.this.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                let _ = this.update(cx, |k, cx| {
                    if matches!(k.gesture, Gesture::Idle) {
                        k.hover(None, cx);
                    }
                });
            }
        });
        let this = self.this;
        window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && over(e.position, window) {
                let delta_y = -f64::from(f32::from(e.delta.pixel_delta(gpui::px(WHEEL_LINE)).y));
                let _ = this.update(cx, |k, cx| k.wheel(g.stage(e.position), delta_y, cx));
            }
        });
    }
}

const EDGE_PIECES: u32 = 12;

/// The quadratic `a`, `c`, `b` at `t`.
fn quad_at(a: Point, c: Point, b: Point, t: f64) -> Point {
    let (u, v, w) = ((1.0 - t) * (1.0 - t), 2.0 * (1.0 - t) * t, t * t);
    Point {
        x: u * a.x + v * c.x + w * b.x,
        y: u * a.y + v * c.y + w * b.y,
    }
}

/// The control point of the quadratic's piece from `t0` to `t1` (its blossom).
fn sub_control(a: Point, c: Point, b: Point, t0: f64, t1: f64) -> Point {
    let (u, v, w) = (
        (1.0 - t0) * (1.0 - t1),
        (1.0 - t0) * t1 + t0 * (1.0 - t1),
        t0 * t1,
    );
    Point {
        x: u * a.x + v * c.x + w * b.x,
        y: u * a.y + v * c.y + w * b.y,
    }
}

/// A quadratic's tight box: its ends and any axis extreme between them.
fn curve_bounds(
    p0: gpui::Point<Pixels>,
    ctrl: gpui::Point<Pixels>,
    p2: gpui::Point<Pixels>,
) -> Bounds<Pixels> {
    let axis = |a: f32, b: f32, c: f32| {
        let d = a - 2.0 * b + c;
        let t = if d == 0.0 { -1.0 } else { (a - b) / d };
        let ends = (a.min(c), a.max(c));
        if t > 0.0 && t < 1.0 {
            let v = (1.0 - t) * (1.0 - t) * a + 2.0 * (1.0 - t) * t * b + t * t * c;
            (ends.0.min(v), ends.1.max(v))
        } else {
            ends
        }
    };
    let (x0, x1) = axis(f32::from(p0.x), f32::from(ctrl.x), f32::from(p2.x));
    let (y0, y1) = axis(f32::from(p0.y), f32::from(ctrl.y), f32::from(p2.y));
    Bounds::from_corners(
        point(gpui::px(x0), gpui::px(y0)),
        point(gpui::px(x1), gpui::px(y1)),
    )
}

/// A two-stop gradient that GPUI's path shader resolves to `ca` at `a` and `cb` at `b`. The shader
/// measures from the centre of the outline's box along the angle, stretched to the box's long
/// side, so the stops sit where `a` and `b` project.
fn along(
    a: gpui::Point<Pixels>,
    b: gpui::Point<Pixels>,
    bounds: Bounds<Pixels>,
    ca: Hsla,
    cb: Hsla,
) -> Background {
    let (vx, vy) = (f32::from(b.x - a.x), f32::from(b.y - a.y));
    if vx == 0.0 && vy == 0.0 {
        return ca.into();
    }
    // CSS degrees: 0 points up, 90 right.
    let angle = vx.atan2(-vy).to_degrees();
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let radians = ((angle % 360.0) - 90.0).to_radians();
    let (mut dx, mut dy) = (radians.cos(), radians.sin());
    if w > h {
        dy *= h / w;
    } else {
        dx *= w / h;
    }
    let extent = if dx.abs() > dy.abs() { w } else { h };
    let length = (dx * dx + dy * dy).sqrt();
    let centre = bounds.center();
    let at = |p: gpui::Point<Pixels>| {
        (f32::from(p.x - centre.x) * dx + f32::from(p.y - centre.y) * dy) / (length * extent) + 0.5
    };
    let (ua, ub) = (at(a), at(b));
    if ua <= ub {
        linear_gradient(angle, linear_color_stop(ca, ua), linear_color_stop(cb, ub))
    } else {
        linear_gradient(angle, linear_color_stop(cb, ub), linear_color_stop(ca, ua))
    }
}

/// `feGaussianBlur stdDeviation="6"` over a disc, clipped to the filter's region (the disc's box
/// grown 80% each side). GPUI's shadow blur radius is the Gaussian's sigma.
fn paint_glow(
    centre: gpui::Point<Pixels>,
    radius: Pixels,
    sigma: Pixels,
    color: Hsla,
    window: &mut Window,
) {
    let disc = Bounds::centered_at(centre, size(radius * 2.0, radius * 2.0));
    let region = Bounds::centered_at(centre, size(radius * 5.2, radius * 5.2));
    window.with_content_mask(Some(ContentMask { bounds: region }), |window| {
        window.paint_drop_shadows(
            disc,
            Corners::all(radius),
            &[BoxShadow {
                color,
                offset: point(gpui::px(0.0), gpui::px(0.0)),
                blur_radius: sigma,
                spread_radius: gpui::px(0.0),
                inset: false,
            }],
        );
    });
}

/// The grain rect: `kgf-grain`'s noise tiled over its filter region, inside the canvas.
fn paint_grain(region: Bounds<Pixels>, clip: Bounds<Pixels>, window: &mut Window) {
    let Some(grain) = GRAIN_IMAGE.get() else {
        return;
    };
    let area = region.intersect(&clip);
    if area.is_empty() {
        return;
    }
    // Texel for device pixel, from a pixel-aligned origin, so tile edges sample no padding.
    let scale = window.scale_factor();
    let tile = gpui::px(GRAIN_TILE as f32 / scale);
    let snap = |v: Pixels| gpui::px((f32::from(v) * scale).round() / scale);
    let (x0, y0) = (snap(region.origin.x), snap(region.origin.y));
    let first = |from: Pixels, at: Pixels| ((at - from) / tile).floor() as i32;
    let last = |from: Pixels, to: Pixels| ((to - from) / tile).ceil() as i32;
    for row in first(y0, area.top())..last(y0, area.bottom()) {
        for col in first(x0, area.left())..last(x0, area.right()) {
            let cell = Bounds::new(
                point(x0 + tile * col as f32, y0 + tile * row as f32),
                size(tile, tile),
            );
            let _ = window.paint_image(area, cell, Corners::default(), grain.clone(), 0, false);
        }
    }
}

/// `kgf-bg` over [`BACKDROP`] and its margin: `nebula-bg-0` at the core, `nebula-bg-1` at 0.18,
/// the surface from 0.42, so its edge meets the page's own surface.
fn backdrop_image([bg_0, bg_1, surface]: [Hsla; 3]) -> RenderImage {
    let (w, h) = BACKDROP_PX;
    let m = BACKDROP_MARGIN;
    let rgb = |c: Hsla| {
        let c = c.to_rgb();
        [c.r as f64 * 255.0, c.g as f64 * 255.0, c.b as f64 * 255.0]
    };
    let stops = [(0.0, rgb(bg_0)), (0.18, rgb(bg_1)), (0.42, rgb(surface))];
    let [x0, y0, x1, y1] = BACKDROP;
    let pixels: Vec<u8> = (0..h + 2 * m)
        .flat_map(|j| (0..w + 2 * m).map(move |i| (i, j)))
        .flat_map(|(i, j)| {
            let p = Point {
                x: x0 + (f64::from(i) - f64::from(m) + 0.5) / f64::from(w) * (x1 - x0),
                y: y0 + (f64::from(j) - f64::from(m) + 0.5) / f64::from(h) * (y1 - y0),
            };
            let t = graph::nebula_offset(p);
            let c = match stops.windows(2).find(|s| t <= s[1].0) {
                Some(s) => {
                    let f = (t - s[0].0) / (s[1].0 - s[0].0);
                    [0, 1, 2].map(|k| s[0].1[k] + (s[1].1[k] - s[0].1[k]) * f)
                }
                None => stops[2].1,
            };
            [
                c[2].round() as u8,
                c[1].round() as u8,
                c[0].round() as u8,
                255,
            ]
        })
        .collect();
    bgra(w + 2 * m, h + 2 * m, pixels)
}

fn bgra(w: u32, h: u32, pixels: Vec<u8>) -> RenderImage {
    let buffer = image::RgbaImage::from_raw(w, h, pixels).expect("w * h * 4 bytes");
    RenderImage::new(vec![image::Frame::new(buffer)])
}

/// `kgf-grain`: `feTurbulence type="fractalNoise" baseFrequency="0.9"`, desaturated in linearRGB,
/// at the rect's 0.028 opacity. Computed once off the UI thread and cached here.
static GRAIN_IMAGE: OnceLock<Arc<RenderImage>> = OnceLock::new();
static GRAIN_STARTED: AtomicBool = AtomicBool::new(false);

fn grain_image() -> Arc<RenderImage> {
    let n = GRAIN_TILE;
    let noise = Turbulence::new(0);
    let pixels: Vec<u8> = (0..n)
        .flat_map(|y| (0..n).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let at = [f64::from(x), f64::from(y)];
            let [r, g, b, a] =
                [0, 1, 2, 3].map(|c| ((noise.fractal(c, at, 0.35, n) + 1.0) / 2.0).clamp(0.0, 1.0));
            let grey = (srgb(0.213 * r + 0.715 * g + 0.072 * b) * 255.0).round() as u8;
            [grey, grey, grey, (a * 0.028 * 255.0).round() as u8]
        })
        .collect();
    Arc::new(bgra(n, n, pixels))
}

fn srgb(linear: f64) -> f64 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

/// The SVG 1.1 reference `feTurbulence`, one octave, stitched to a square tile.
struct Turbulence {
    lattice: [usize; 514],
    gradient: Box<[[[f64; 2]; 514]; 4]>,
}

impl Turbulence {
    fn new(seed: i64) -> Self {
        const M: i64 = 2_147_483_647;
        let random = |s: i64| {
            let r = 16807 * (s % 127_773) - 2836 * (s / 127_773);
            if r <= 0 {
                r + M
            } else {
                r
            }
        };
        let mut seed = if seed <= 0 {
            -(seed % (M - 1)) + 1
        } else {
            seed.min(M - 1)
        };
        let mut lattice = [0usize; 514];
        let mut gradient = Box::new([[[0.0f64; 2]; 514]; 4]);
        for channel in gradient.iter_mut() {
            for (i, cell) in channel.iter_mut().take(256).enumerate() {
                lattice[i] = i;
                for v in cell.iter_mut() {
                    seed = random(seed);
                    *v = ((seed % 512) - 256) as f64 / 256.0;
                }
                let s = cell[0].hypot(cell[1]);
                cell[0] /= s;
                cell[1] /= s;
            }
        }
        for i in (1..256).rev() {
            seed = random(seed);
            lattice.swap(i, (seed % 256) as usize);
        }
        for i in 0..258 {
            lattice[256 + i] = lattice[i];
            for channel in gradient.iter_mut() {
                channel[256 + i] = channel[i];
            }
        }
        Self { lattice, gradient }
    }

    /// `turbulence(..., bFractalSum = true)` with one octave over a `tile` x `tile` stitch.
    fn fractal(&self, channel: usize, at: [f64; 2], base: f64, tile: u32) -> f64 {
        let tile = f64::from(tile);
        let lo = (tile * base).floor() / tile;
        let hi = (tile * base).ceil() / tile;
        let freq = if base / lo < hi / base { lo } else { hi };
        let width = (tile * freq + 0.5) as i64;
        let wrap = 4096 + width;
        let lattice = |t: f64| {
            let b0 = t as i64;
            let fix = |b: i64| (if b >= wrap { b - width } else { b }) & 255;
            (fix(b0) as usize, fix(b0 + 1) as usize, t - t.trunc())
        };
        let (bx0, bx1, rx0) = lattice(at[0] * freq + 4096.0);
        let (by0, by1, ry0) = lattice(at[1] * freq + 4096.0);
        let (rx1, ry1) = (rx0 - 1.0, ry0 - 1.0);
        let (i, j) = (self.lattice[bx0], self.lattice[bx1]);
        let q = |b: usize, x: f64, y: f64| {
            let g = self.gradient[channel][b];
            x * g[0] + y * g[1]
        };
        let curve = |t: f64| t * t * (3.0 - 2.0 * t);
        let lerp = |t: f64, a: f64, b: f64| a + t * (b - a);
        let (sx, sy) = (curve(rx0), curve(ry0));
        let a = lerp(
            sx,
            q(self.lattice[i + by0], rx0, ry0),
            q(self.lattice[j + by0], rx1, ry0),
        );
        let b = lerp(
            sx,
            q(self.lattice[i + by1], rx0, ry1),
            q(self.lattice[j + by1], rx1, ry1),
        );
        lerp(sy, a, b)
    }
}
