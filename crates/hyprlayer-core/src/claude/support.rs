use hyprlayer_models::agent::{PermissionMode, Stage};

use crate::contract::support::Support;

fn mode_in_place(
    _stage: Stage,
    _is_lead: bool,
    _from: PermissionMode,
    _to: PermissionMode,
) -> bool {
    true
}

fn stage_rules(stage: Stage) -> &'static str {
    match stage {
        Stage::Research | Stage::Plan => "Edits files; asks before commands; never pushes",
        Stage::Implement => "Edits and commits; asks before other commands; never pushes",
        Stage::Validate => "Asks before edits; never creates files or commits",
        Stage::Commit | Stage::Ship | Stage::Revise | Stage::General => {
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
