use hyprlayer_models::agent::{PermissionMode, Stage};

use crate::contract::support::Support;

fn mode_in_place(
    _stage: Stage,
    _is_lead: bool,
    _from: PermissionMode,
    _to: PermissionMode,
) -> bool {
    false
}

fn stage_rules(stage: Stage) -> &'static str {
    match stage {
        Stage::Research => "Edits the worktree; asks to leave the sandbox",
        Stage::Plan | Stage::Implement => "Edits the worktree and runs commands without asking",
        Stage::Validate => "Read-only sandbox; asks before any change",
        Stage::Commit | Stage::Ship | Stage::Revise | Stage::General => {
            "Edits files; asks before most commands"
        }
    }
}

pub static SUPPORT: Support = Support {
    lead: super::lead::lead_support(),
    limits: super::limits::limit_support,
    mode_in_place,
    stage_rules,
};
