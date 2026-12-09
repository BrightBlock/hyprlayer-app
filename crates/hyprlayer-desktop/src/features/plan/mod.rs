//! The plan surface (`src/features/plan/`): a thoughts plan's phases, progress, approval and
//! build-until-met, shown as the workstream aside's Plan panel.

pub use crate::plan_doc as doc;
pub use crate::plan_doc::tracker;
pub use crate::plan_doc::{chip_label, stem};
mod view;
pub(crate) mod widgets;

use gpui::{App, AppContext as _, Entity, Window};

use crate::features::session::transcript::Transcript;
use crate::services::Services;
use crate::tabs::kinds::TabPlace;
use crate::tabs::tree::TabSpec;

pub use view::PlanView;

/// The workstream aside's Plan panel over `path`. It sits in no pane, so the tab id it writes
/// back to names none, as ids count up from one. `inline` is the transcript that holds the
/// plan's text, for the inline key, which has no doc to read.
pub fn aside(
    services: Services,
    workstream: &str,
    project: &str,
    path: &str,
    inline: Option<Entity<Transcript>>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<PlanView> {
    let place = TabPlace {
        workstream: workstream.to_string(),
        project: project.to_string(),
        tab: u32::MAX,
        spec: TabSpec::default(),
    };
    cx.new(|cx| PlanView::new(services, place, path, inline, window, cx))
}
