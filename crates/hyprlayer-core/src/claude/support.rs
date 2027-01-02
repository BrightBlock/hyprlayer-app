use hyprlayer_models::agent::{PermissionMode, Stage};

use crate::contract::support::{OrphanCheck, ShellReading, StagePrompts, Support, Transcripts};
use crate::pipeline::COMMIT_PROMPT_DEFAULT;

fn orphan_matches(cmdline: &str, session_id: &str) -> bool {
    cmdline.split_whitespace().any(|token| token == session_id)
}

fn normalize_effort(effort: &str, model: Option<&str>) -> Option<String> {
    let effort = effort.trim();
    if effort.is_empty() {
        return None;
    }
    let lower_model = model.unwrap_or_default().to_ascii_lowercase();
    if lower_model.contains("haiku") {
        return None;
    }
    if effort == "ultracode" {
        let is_opus = lower_model.is_empty() || lower_model.contains("opus");
        return is_opus.then(|| "ultracode".into());
    }
    matches!(effort, "low" | "medium" | "high" | "xhigh" | "max").then(|| effort.to_string())
}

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
    hooks: super::hooks::HOOKS,
    orphan: OrphanCheck {
        matches: orphan_matches,
        needs_start_time: false,
    },
    prompts: StagePrompts {
        commit_default: COMMIT_PROMPT_DEFAULT,
        pty_commit_default: COMMIT_PROMPT_DEFAULT,
        pty_keeps_slash_skill: true,
        ..StagePrompts::PLAIN
    },
    slash: super::slash::SLASH,
    effort: normalize_effort,
    transcripts: Some(Transcripts {
        leftover: super::history::leftover,
        messages_read: super::history::messages_read,
        relocate: super::history::relocate_transcript,
    }),
    tool_images: Some(super::tool_images::find),
    mode_in_place,
    stage_rules,
    shell_reading: ShellReading {
        bash_is_posix_on_windows: true,
        ..ShellReading::DEFAULT
    },
    terminal: super::terminal::TERMINAL,
};
