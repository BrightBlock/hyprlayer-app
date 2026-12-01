//! The plan surface (`src/features/plan/`): a thoughts plan's phases, progress, approval and
//! build-until-met, opened as a `plan` tab keyed by the doc's path.

pub mod doc;
pub mod tracker;
mod view;
pub(crate) mod widgets;

use gpui::App;
use hyprlayer_models::WorkstreamDoc;

use crate::services::Services;
use crate::tabs::kinds;
use crate::tabs::tree::TabSpec;

pub const KIND: &str = "plan";

pub fn register(services: Services, cx: &mut App) {
    kinds::register(KIND, view::PlanKind(services), cx);
}

pub fn tab(path: &str) -> TabSpec {
    TabSpec {
        kind: KIND.into(),
        key: Some(path.to_string()),
        title: stem(path).to_string(),
        ..Default::default()
    }
}

/// Attached as the plan, or in a `plans` directory on either separator.
pub fn is_plan(doc: &WorkstreamDoc) -> bool {
    doc.role == "plan" || {
        let parts: Vec<&str> = doc.doc_path.split(['/', '\\']).collect();
        parts[..parts.len().saturating_sub(1)].contains(&"plans")
    }
}

/// A plan's file name without `.md`, what its chip and tab say before the doc is read.
pub fn stem(path: &str) -> &str {
    let name = doc::basename(path);
    name.strip_suffix(".md").unwrap_or(name)
}

/// `chipLabel`: the stem without a leading `YYYY-MM-DD-`.
pub fn chip_label(path: &str) -> &str {
    let stem = stem(path);
    let dated = stem.len() >= 10
        && stem.bytes().take(10).enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        });
    match dated {
        true => Some(stem[10..].strip_prefix('-').unwrap_or(&stem[10..]))
            .filter(|s| !s.is_empty())
            .unwrap_or(stem),
        false => stem,
    }
}
