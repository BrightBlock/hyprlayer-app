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
        adopted: false,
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
