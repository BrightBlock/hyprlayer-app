use std::path::Path;

use hyprlayer_models::agent::{PermissionMode, Stage};

use super::AgyPosture;
use crate::contract::support::{OrphanCheck, StagePrompts, Support};
use crate::pipeline::COMMIT_PROMPT_NO_ASK_TOOL;

fn orphan_matches(cmdline: &str, _session_id: &str) -> bool {
    cmdline.split_whitespace().any(|token| {
        Path::new(token)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("agy") || name.eq_ignore_ascii_case("agy.exe")
            })
    }) && cmdline.split_whitespace().any(|token| token == "acp")
}

fn normalize_effort(effort: &str, _model: Option<&str>) -> Option<String> {
    let effort = effort.trim();
    matches!(
        effort,
        "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    )
    .then(|| effort.to_string())
}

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
    orphan: OrphanCheck {
        matches: orphan_matches,
        needs_start_time: true,
    },
    prompts: StagePrompts {
        implement_notes_in_prompt: false,
        commit_default: COMMIT_PROMPT_NO_ASK_TOOL,
        pty_commit_default: COMMIT_PROMPT_NO_ASK_TOOL,
        pty_keeps_slash_skill: false,
        plan_suffix: None,
        research_suffix: None,
        commit_phase_two: None,
        plan_phase_two: None,
        research_phase_two: None,
    },
    slash: super::slash::SLASH,
    effort: normalize_effort,
    mode_in_place,
    stage_rules,
};
