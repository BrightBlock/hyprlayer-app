//! `graph.ts`'s `simulate` and `typeColor`, and `KnowledgeGraph.tsx`'s `spread`, ranking, edge
//! bends, view and masks, as pure functions over the 960x640 stage. Positions match JavaScriptCore's
//! bit for bit on macOS, where both call the system libm; Windows' WebView2 lays out with V8's own.

use std::collections::HashMap;
use std::hint::black_box;

use super::model::{EdgeKind, Graph};

pub const WIDTH: f64 = 960.0;
pub const HEIGHT: f64 = 640.0;
const STAGE_PAD: f64 = 28.0;
const SPREAD: f64 = 0.68;
const GLOW_NODES: usize = 12;
const MIN_SCALE: f64 = 0.3;
const MAX_SCALE: f64 = 6.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// `typeColor`'s answer, named so the theme resolves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Research,
    Plan,
    Handoff,
    Ship,
    Commit,
    /// `--color-nebula-<n + 1>`.
    Nebula(usize),
}

pub fn type_tone(kind: &str) -> Tone {
    match kind {
        "research" => Tone::Research,
        "plan" => Tone::Plan,
        "handoff" => Tone::Handoff,
        "pr" => Tone::Ship,
        "note" => Tone::Commit,
        "other" => Tone::Nebula(2),
        _ => {
            let h = kind
                .encode_utf16()
                .fold(0u32, |h, u| h.wrapping_mul(31).wrapping_add(u32::from(u)));
            Tone::Nebula((h % 5) as usize)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub id: String,
    /// `truncate(title, 36)`.
    pub label: String,
    pub tone: Tone,
    pub degree: usize,
    pub radius: f64,
    pub glow: bool,
    pub at: Point,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub a: usize,
    pub b: usize,
    pub kind: EdgeKind,
    /// Both ends' type, when they share one; else the edge takes the nebula gradient.
    pub tone: Option<Tone>,
}

/// What `KnowledgeGraph` paints for a graph, before hover, drags and the view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub nodes: Vec<Placed>,
    pub edges: Vec<Link>,
    pub neighbors: Vec<Vec<usize>>,
    pub hub: Option<usize>,
    pub iterations: usize,
}

/// JS's `x || fallback` on a number: zero and NaN fall back.
fn or(v: f64, fallback: f64) -> f64 {
    if v == 0.0 || v.is_nan() {
        fallback
    } else {
        v
    }
}

fn clamp(v: f64, min: f64, max: f64) -> f64 {
    if v < min {
        min
    } else if v > max {
        max
    } else {
        v
    }
}

/// `minX, minY, maxX, maxY` as the JS loops find them.
fn extent(pos: &[Point]) -> (f64, f64, f64, f64) {
    pos.iter().fold(
        (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ),
        |(min_x, min_y, max_x, max_y), p| {
            (
                if p.x < min_x { p.x } else { min_x },
                if p.y < min_y { p.y } else { min_y },
                if p.x > max_x { p.x } else { max_x },
                if p.y > max_y { p.y } else { max_y },
            )
        },
    )
}

/// `simulate`: Fruchterman-Reingold from a golden-angle seed, then `fitToBox`. Every sum runs in
/// the JS order, since a last-bit difference compounds over the iterations.
fn simulate(graph: &Graph, width: f64, height: f64, iterations: usize) -> Vec<Point> {
    let n = graph.nodes.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![Point {
            x: width / 2.0,
            y: height / 2.0,
        }];
    }
    let index: HashMap<&str, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id.as_str(), i))
        .collect();
    let k = (width * height / n as f64).sqrt();
    let (cx, cy) = (width / 2.0, height / 2.0);
    let seed = width.min(height) / 4.0;
    let mut pos: Vec<Point> = (0..n)
        .map(|i| {
            let i = i as f64;
            let angle = (2.0 * std::f64::consts::PI * i) / n as f64;
            let r = seed * (0.55 + 0.45 * ((i * 0.6180339887) % 1.0));
            // Kept apart: LLVM fuses a sin and cos of one value into `sincos`, whose bits differ.
            Point {
                x: cx + r * black_box(angle).cos(),
                y: cy + r * black_box(angle).sin(),
            }
        })
        .collect();
    let edges: Vec<(usize, usize)> = graph
        .edges
        .iter()
        .filter_map(|e| {
            Some((
                *index.get(e.source.as_str())?,
                *index.get(e.target.as_str())?,
            ))
        })
        .collect();
    let mut disp = vec![Point::default(); n];
    let max_step = width.min(height) / 8.0;
    let gravity = 0.04;
    for iter in 0..iterations {
        let temp = max_step * (1.0 - iter as f64 / iterations as f64);
        disp.fill(Point::default());
        for i in 0..n {
            for j in i + 1..n {
                let (mut dx, mut dy) = (pos[i].x - pos[j].x, pos[i].y - pos[j].y);
                let mut dist = dx.hypot(dy);
                if dist < 0.01 {
                    dx = (i as f64 - j as f64) * 0.01;
                    dy = 0.01;
                    dist = dx.hypot(dy);
                }
                let force = (k * k) / dist;
                let (fx, fy) = ((dx / dist) * force, (dy / dist) * force);
                disp[i].x += fx;
                disp[i].y += fy;
                disp[j].x -= fx;
                disp[j].y -= fy;
            }
        }
        for &(a, b) in &edges {
            let (dx, dy) = (pos[a].x - pos[b].x, pos[a].y - pos[b].y);
            let dist = or(dx.hypot(dy), 0.01);
            let force = (dist * dist) / k;
            let (fx, fy) = ((dx / dist) * force, (dy / dist) * force);
            disp[a].x -= fx;
            disp[a].y -= fy;
            disp[b].x += fx;
            disp[b].y += fy;
        }
        for (p, d) in pos.iter_mut().zip(disp.iter_mut()) {
            d.x += (cx - p.x) * gravity * k;
            d.y += (cy - p.y) * gravity * k;
            let len = or(d.x.hypot(d.y), 0.01);
            p.x += (d.x / len) * len.min(temp);
            p.y += (d.y / len) * len.min(temp);
        }
    }
    fit_to_box(&pos, width, height, 32.0)
}

fn fit_to_box(pos: &[Point], width: f64, height: f64, pad: f64) -> Vec<Point> {
    let (min_x, min_y, max_x, max_y) = extent(pos);
    let (span_x, span_y) = (or(max_x - min_x, 1.0), or(max_y - min_y, 1.0));
    let scale = ((width - 2.0 * pad) / span_x).min((height - 2.0 * pad) / span_y);
    let offset_x = pad + ((width - 2.0 * pad) - span_x * scale) / 2.0;
    let offset_y = pad + ((height - 2.0 * pad) - span_y * scale) / 2.0;
    pos.iter()
        .map(|p| Point {
            x: offset_x + (p.x - min_x) * scale,
            y: offset_y + (p.y - min_y) * scale,
        })
        .collect()
}

/// `spread`: stretch to the stage, then push points outward along the ellipse.
fn spread(pos: Vec<Point>) -> Vec<Point> {
    if pos.len() < 2 {
        return pos;
    }
    let (min_x, min_y, max_x, max_y) = extent(&pos);
    let sx = (WIDTH - 2.0 * STAGE_PAD) / or(max_x - min_x, 1.0);
    let sy = (HEIGHT - 2.0 * STAGE_PAD) / or(max_y - min_y, 1.0);
    let (cx, cy) = (WIDTH / 2.0, HEIGHT / 2.0);
    let (rx, ry) = (WIDTH / 2.0 - STAGE_PAD, HEIGHT / 2.0 - STAGE_PAD);
    pos.iter()
        .map(|p| {
            let x = STAGE_PAD + (p.x - min_x) * sx;
            let y = STAGE_PAD + (p.y - min_y) * sy;
            let rho = ((x - cx) / rx).hypot((y - cy) / ry);
            if !(1e-4..1.0).contains(&rho) {
                return Point { x, y };
            }
            let boost = rho.powf(SPREAD) / rho;
            Point {
                x: clamp(cx + (x - cx) * boost, STAGE_PAD, WIDTH - STAGE_PAD),
                y: clamp(cy + (y - cy) * boost, STAGE_PAD, HEIGHT - STAGE_PAD),
            }
        })
        .collect()
}

/// KnowledgeGraph's memos and layout effect: the linked nodes (or all, when none link), laid out,
/// ranked for the glow and the hub.
pub fn lay_out(full: &Graph) -> Layout {
    let linked: Vec<_> = full
        .nodes
        .iter()
        .filter(|n| n.degree > 0)
        .cloned()
        .collect();
    let graph = if linked.is_empty() {
        full.clone()
    } else {
        Graph {
            nodes: linked,
            edges: full.edges.clone(),
        }
    };
    let iterations = if graph.nodes.len() > 140 { 220 } else { 300 };
    let at = spread(simulate(&graph, WIDTH, HEIGHT, iterations));
    let mut ranked: Vec<usize> = (0..graph.nodes.len()).collect();
    ranked.sort_by(|a, b| graph.nodes[*b].degree.cmp(&graph.nodes[*a].degree));
    let glow: Vec<usize> = ranked
        .iter()
        .take(GLOW_NODES)
        .copied()
        .filter(|&i| graph.nodes[i].degree >= 3)
        .collect();
    let index: HashMap<&str, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let edges: Vec<Link> = graph
        .edges
        .iter()
        .filter_map(|e| {
            let (a, b) = (
                *index.get(e.source.as_str())?,
                *index.get(e.target.as_str())?,
            );
            let (ka, kb) = (&graph.nodes[a].kind, &graph.nodes[b].kind);
            Some(Link {
                a,
                b,
                kind: e.kind,
                tone: (!ka.is_empty() && ka == kb).then(|| type_tone(ka)),
            })
        })
        .collect();
    let neighbors = edges
        .iter()
        .fold(vec![Vec::new(); graph.nodes.len()], |mut n, e| {
            n[e.a].push(e.b);
            n[e.b].push(e.a);
            n
        });
    let nodes = graph
        .nodes
        .iter()
        .zip(at)
        .enumerate()
        .map(|(i, (node, at))| Placed {
            id: node.id.clone(),
            label: truncate(&node.title, 36),
            tone: type_tone(&node.kind),
            degree: node.degree,
            radius: 1.4 + ((node.degree as f64).sqrt() * 0.7).min(2.8),
            glow: glow.contains(&i),
            at,
        })
        .collect();
    Layout {
        nodes,
        edges,
        neighbors,
        hub: ranked
            .first()
            .copied()
            .filter(|&i| graph.nodes[i].degree > 0),
        iterations,
    }
}

impl Layout {
    /// `isLit`: everything, or the hovered node and its neighbours.
    pub fn lit(&self, node: usize, hovered: Option<usize>) -> bool {
        hovered.is_none_or(|h| h == node || self.neighbors[h].contains(&node))
    }

    pub fn node_opacity(&self, node: usize, hovered: Option<usize>) -> f64 {
        if self.lit(node, hovered) {
            1.0
        } else {
            0.18
        }
    }

    pub fn edge_opacity(&self, edge: usize, hovered: Option<usize>) -> f64 {
        let e = &self.edges[edge];
        match hovered {
            None if e.kind == EdgeKind::Ref => 0.45,
            None => 0.25,
            Some(h) if e.a == h || e.b == h => 0.95,
            Some(_) => 0.06,
        }
    }

    /// The node a graph point falls on: the last painted whose hit circle holds it.
    pub fn node_at(&self, at: impl Fn(usize) -> Point, g: Point) -> Option<usize> {
        (0..self.nodes.len()).rev().find(|&i| {
            let p = at(i);
            (g.x - p.x).hypot(g.y - p.y) <= (self.nodes[i].radius + 5.0).max(8.0)
        })
    }
}

/// `curvedPath`'s control point for the edge at `index`.
pub fn control(a: Point, b: Point, index: usize) -> Point {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = or(dx.hypot(dy), 1.0);
    let bend = 22f64.min(len * 0.16) * if index.is_multiple_of(2) { 1.0 } else { -1.0 };
    Point {
        x: (a.x + b.x) / 2.0 - (dy / len) * bend,
        y: (a.y + b.y) / 2.0 + (dx / len) * bend,
    }
}

/// `truncate`, counting UTF-16 units.
pub fn truncate(title: &str, max: usize) -> String {
    let units: Vec<u16> = title.encode_utf16().collect();
    if units.len() > max {
        String::from_utf16_lossy(&units[..max - 1]) + "…"
    } else {
        title.to_string()
    }
}

/// The pan and zoom: graph point `g` sits at stage point `t + scale * g`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub scale: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Default for View {
    fn default() -> Self {
        Self {
            scale: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }
}

impl View {
    pub fn to_graph(self, p: Point) -> Point {
        Point {
            x: (p.x - self.tx) / self.scale,
            y: (p.y - self.ty) / self.scale,
        }
    }

    pub fn to_stage(self, g: Point) -> Point {
        Point {
            x: self.tx + self.scale * g.x,
            y: self.ty + self.scale * g.y,
        }
    }

    /// The wheel's zoom about stage point `at`, for a DOM `deltaY`.
    pub fn zoomed(self, at: Point, delta_y: f64) -> Self {
        let g = self.to_graph(at);
        let scale = clamp(self.scale * (-delta_y * 0.0015).exp(), MIN_SCALE, MAX_SCALE);
        Self {
            scale,
            tx: at.x - g.x * scale,
            ty: at.y - g.y * scale,
        }
    }
}

/// A dragged node stays on the stage.
pub fn clamp_to_stage(g: Point) -> Point {
    Point {
        x: clamp(g.x, 0.0, WIDTH),
        y: clamp(g.y, 0.0, HEIGHT),
    }
}

/// `preserveAspectRatio="xMidYMid meet"`: the stage's scale and offset in its box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub s: f64,
    pub x: f64,
    pub y: f64,
}

impl Fit {
    pub fn new(width: f64, height: f64) -> Self {
        let s = (width / WIDTH).min(height / HEIGHT);
        Self {
            s,
            x: (width - WIDTH * s) / 2.0,
            y: (height - HEIGHT * s) / 2.0,
        }
    }

    pub fn to_box(self, p: Point) -> Point {
        Point {
            x: self.x + self.s * p.x,
            y: self.y + self.s * p.y,
        }
    }

    pub fn to_stage(self, p: Point) -> Point {
        Point {
            x: (p.x - self.x) / self.s,
            y: (p.y - self.y) / self.s,
        }
    }
}

/// A gradient's value at `t` over `(offset, value)` stops, padded past both ends.
fn ramp(stops: &[(f64, f64)], t: f64) -> f64 {
    let first = stops[0];
    let last = stops[stops.len() - 1];
    if t <= first.0 {
        return first.1;
    }
    stops.windows(2).find(|w| t <= w[1].0).map_or(last.1, |w| {
        let f = (t - w[0].0) / (w[1].0 - w[0].0);
        w[0].1 + (w[1].1 - w[0].1) * f
    })
}

/// `kgf-vignette`'s alpha at a stage point.
pub fn vignette(p: Point) -> f64 {
    const FADE: [(f64, f64); 9] = [
        (0.28, 1.0),
        (0.36, 0.95),
        (0.44, 0.83),
        (0.52, 0.67),
        (0.6, 0.49),
        (0.68, 0.31),
        (0.76, 0.16),
        (0.84, 0.05),
        (0.92, 0.0),
    ];
    ramp(&FADE, (p.x / WIDTH - 0.5).hypot(p.y / HEIGHT - 0.44) / 0.56)
}

/// `kgf-bg`'s offset at a stage point: its stops sit at 0, 0.18 and 0.42.
pub fn nebula_offset(p: Point) -> f64 {
    (p.x / WIDTH - 0.58).hypot(p.y / HEIGHT - 0.42)
}

/// `kgf-edge`'s offset at a graph point, from (0, 0) to (960, 640): nebula 1, 3 at 0.55, then 5.
pub fn edge_offset(g: Point) -> f64 {
    ((g.x * WIDTH + g.y * HEIGHT) / (WIDTH * WIDTH + HEIGHT * HEIGHT)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use hyprlayer_core::index::indexer::DocMeta;
    use serde_json::Value;

    use super::*;
    use crate::features::dashboard::model::build_graph;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("graph.fixture.json")).expect("the fixture parses")
    }

    fn bits(v: &Value) -> f64 {
        f64::from_bits(u64::from_str_radix(v.as_str().expect("hex"), 16).expect("hex bits"))
    }

    fn css(tone: Tone) -> String {
        match tone {
            Tone::Research => "var(--color-research)".into(),
            Tone::Plan => "var(--color-plan)".into(),
            Tone::Handoff => "var(--color-handoff)".into(),
            Tone::Ship => "var(--color-ship)".into(),
            Tone::Commit => "var(--color-commit)".into(),
            Tone::Nebula(n) => format!("var(--color-nebula-{})", n + 1),
        }
    }

    /// `M{a}Q{c} {b}` with each number to one decimal.
    fn path_control(d: &str) -> Point {
        let q = &d[d.find('Q').expect("a Q") + 1..];
        let mut n = q.split(' ').map(|v| v.parse::<f64>().expect("a number"));
        Point {
            x: n.next().expect("cx"),
            y: n.next().expect("cy"),
        }
    }

    #[test]
    fn layouts_match_javascriptcore() {
        let f = fixture();
        let inputs = f["input"]["cases"].as_array().expect("cases");
        let outputs = f["jsc"]["cases"].as_array().expect("cases");
        for (input, want) in inputs.iter().zip(outputs) {
            let name = want["name"].as_str().expect("name");
            let docs: Vec<DocMeta> =
                serde_json::from_value(input["docs"].clone()).expect("docs parse");
            let got = lay_out(&build_graph(&docs));
            assert_eq!(
                got.iterations as u64, want["iterations"],
                "{name}: iterations"
            );
            let ids: Vec<&str> = got.nodes.iter().map(|n| n.id.as_str()).collect();
            let want_ids: Vec<&str> = want["nodes"]
                .as_array()
                .expect("nodes")
                .iter()
                .map(|n| n["id"].as_str().expect("id"))
                .collect();
            assert_eq!(ids, want_ids, "{name}: node order");
            for (node, w) in got
                .nodes
                .iter()
                .zip(want["nodes"].as_array().expect("nodes"))
            {
                assert_eq!(
                    node.degree as u64, w["degree"],
                    "{name}: {} degree",
                    node.id
                );
            }
            let edges: Vec<(String, String, &str)> = got
                .edges
                .iter()
                .map(|e| {
                    let kind = match e.kind {
                        EdgeKind::Ref => "ref",
                        EdgeKind::Topic => "topic",
                    };
                    (got.nodes[e.a].id.clone(), got.nodes[e.b].id.clone(), kind)
                })
                .collect();
            let want_edges: Vec<(String, String, &str)> = want["edges"]
                .as_array()
                .expect("edges")
                .iter()
                .map(|e| {
                    (
                        e[0].as_str().expect("a").to_string(),
                        e[1].as_str().expect("b").to_string(),
                        e[2].as_str().expect("kind"),
                    )
                })
                .collect();
            assert_eq!(edges, want_edges, "{name}: edges");
            // Off macOS the simulation compounds libm's last bits, moving larger graphs by many
            // pixels; only these cases stay close enough to compare.
            let placed =
                cfg!(target_os = "macos") || matches!(name, "single" | "pair" | "isolated");
            let slack = if cfg!(target_os = "macos") {
                1e-8
            } else {
                1e-6
            };
            for (node, p) in got
                .nodes
                .iter()
                .zip(want["layout"].as_array().expect("layout"))
                .filter(|_| placed)
            {
                let (x, y) = (bits(&p[0]), bits(&p[1]));
                assert!(
                    (node.at.x - x).abs() <= slack && (node.at.y - y).abs() <= slack,
                    "{name}: {} at {:?}, JSC has ({}, {})",
                    node.id,
                    node.at,
                    x,
                    y,
                );
            }
            let glow: Vec<&str> = got
                .nodes
                .iter()
                .filter(|n| n.glow)
                .map(|n| n.id.as_str())
                .collect();
            let mut want_glow: Vec<&str> = want["glow"]
                .as_array()
                .expect("glow")
                .iter()
                .map(|g| g.as_str().expect("id"))
                .collect();
            want_glow.sort_by_key(|id| ids.iter().position(|n| n == id));
            assert_eq!(glow, want_glow, "{name}: glow");
            assert_eq!(
                got.hub.map(|h| got.nodes[h].id.as_str()),
                want["hub"].as_str(),
                "{name}: hub"
            );
            for (i, (edge, d)) in got
                .edges
                .iter()
                .zip(want["paths"].as_array().expect("paths"))
                .enumerate()
                .filter(|_| placed)
            {
                let c = control(got.nodes[edge.a].at, got.nodes[edge.b].at, i);
                let w = path_control(d.as_str().expect("a path"));
                assert!(
                    (c.x - w.x).abs() <= 0.05 + 1e-9 && (c.y - w.y).abs() <= 0.05 + 1e-9,
                    "{name}: edge {i} bends to {c:?}, Tauri's path is {d}"
                );
            }
            for node in &got.nodes {
                let r = 1.4 + ((node.degree as f64).sqrt() * 0.7).min(2.8);
                assert_eq!(node.radius, r, "{name}: {} radius", node.id);
            }
        }
    }

    #[test]
    fn type_tones_match_type_color() {
        for pair in fixture()["jsc"]["types"].as_array().expect("types") {
            let kind = pair[0].as_str().expect("type");
            assert_eq!(css(type_tone(kind)), pair[1], "type {kind:?}");
        }
    }

    #[test]
    fn labels_truncate_by_utf16_units() {
        for pair in fixture()["jsc"]["titles"].as_array().expect("titles") {
            let title = pair[0].as_str().expect("title");
            // A cut surrogate pair can't live in a String; it reads as U+FFFD.
            let units: Vec<u16> = pair[1]
                .as_array()
                .expect("units")
                .iter()
                .map(|u| u.as_u64().expect("a unit") as u16)
                .collect();
            let want = String::from_utf16_lossy(&units);
            assert_eq!(truncate(title, 36), want, "title {title:?}");
        }
    }
}
