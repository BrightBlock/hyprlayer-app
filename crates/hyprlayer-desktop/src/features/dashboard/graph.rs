//! `graph.ts`'s `simulate` and `typeColor`, and `KnowledgeGraph.tsx`'s `spread`, ranking and edge
//! bends, as pure functions. Positions match Tauri's bit for bit where both use the system libm.

use super::model::{EdgeKind, Graph};

pub const WIDTH: f64 = 960.0;
pub const HEIGHT: f64 = 640.0;

#[derive(Clone, Copy, Debug, PartialEq)]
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

pub fn type_tone(_kind: &str) -> Tone {
    todo!()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub id: String,
    pub title: String,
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

pub fn lay_out(_full: &Graph) -> Layout {
    todo!()
}

/// `curvedPath`'s control point for the edge at `index`.
pub fn control(_a: Point, _b: Point, _index: usize) -> Point {
    todo!()
}

/// `truncate`, counting UTF-16 units.
pub fn truncate(_title: &str, _max: usize) -> String {
    todo!()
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
            assert_eq!(got.iterations as u64, want["iterations"], "{name}: iterations");
            let ids: Vec<&str> = got.nodes.iter().map(|n| n.id.as_str()).collect();
            let want_ids: Vec<&str> = want["nodes"]
                .as_array()
                .expect("nodes")
                .iter()
                .map(|n| n["id"].as_str().expect("id"))
                .collect();
            assert_eq!(ids, want_ids, "{name}: node order");
            for (node, w) in got.nodes.iter().zip(want["nodes"].as_array().expect("nodes")) {
                assert_eq!(node.degree as u64, w["degree"], "{name}: {} degree", node.id);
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
            for (node, p) in got.nodes.iter().zip(want["layout"].as_array().expect("layout")) {
                assert_eq!(
                    (node.at.x.to_bits(), node.at.y.to_bits()),
                    (bits(&p[0]).to_bits(), bits(&p[1]).to_bits()),
                    "{name}: {} at {:?}, JSC has ({}, {})",
                    node.id,
                    node.at,
                    bits(&p[0]),
                    bits(&p[1]),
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
