use hyprlayer_models::agent::{PermissionMode, Stage};

use super::AgyPosture;
use crate::contract::support::Support;

fn mode_in_place(stage: Stage, is_lead: bool, from: PermissionMode, to: PermissionMode) -> bool {
    if is_lead {
        !AgyPosture::for_lead(from).needs_relaunch(AgyPosture::for_lead(to))
    } else {
        !AgyPosture::for_stage(stage, from).needs_relaunch(AgyPosture::for_stage(stage, to))
    }
}

fn stage_rules(stage: Stage) -> &'static str {
    match stage {
        Stage::Validate => "Read-only; asks before commands and unknown tools",
        Stage::Commit => "Edits files; asks before every command",
        Stage::Plan | Stage::Implement => "Edits files; asks before commands",
        Stage::Research | Stage::Ship | Stage::Revise | Stage::General => {
            "Asks before edits and commands"
        }
    }
}

pub static SUPPORT: Support = Support {
    lead: super::lead::lead_support(),
    limits: super::limits::limit_support,
    mode_in_place,
    stage_rules,
};
