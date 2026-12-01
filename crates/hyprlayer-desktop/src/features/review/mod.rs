//! The plan's lifecycle after it is built (`src/features/review/`): validation, review and ship,
//! read by the plan tab and the transcript. One global holds what every surface shares.

pub mod checklist;
pub mod flow;
pub mod goal_actions;
pub mod handoff;
pub mod keys;
pub mod lifecycle;
pub mod reads;
pub mod report;
pub mod seams;
pub mod steps;
pub mod widgets;

use std::path::Path;

use gpui::{App, AppContext as _, Entity, Global};

use crate::io::Io;
use crate::services::Services;

#[derive(Clone)]
pub struct Review {
    pub services: Services,
    pub steps: Entity<steps::Steps>,
    pub keys: Entity<keys::PlanKeys>,
}

impl Global for Review {}

pub fn register(services: Services, config_dir: &Path, host: &str, io: &Io, cx: &mut App) {
    let steps = cx.new(|_| steps::Steps::load(config_dir, host, io));
    let keys = {
        let services = services.clone();
        cx.new(|_| keys::PlanKeys::new(services))
    };
    cx.set_global(Review {
        services,
        steps,
        keys,
    });
}
