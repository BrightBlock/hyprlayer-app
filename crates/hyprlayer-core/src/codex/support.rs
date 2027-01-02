use hyprlayer_models::agent::{PermissionMode, Stage};

use crate::contract::support::{OrphanCheck, ShellReading, StagePrompts, Support};

const COMMIT_PROMPT_PLAN: &str = "/commit\n\nThis is a planning turn: do not \
stage, commit, or modify anything — no `git add`, no `git commit`, no file writes. Review \
the working tree with a small number of read-only commands (`git status --short`, \
`git diff --stat`, and at most a few targeted diffs), then propose how you would split and \
word the commit. Finish by asking the user, in a single structured question tool call, two \
things: whether to proceed with the commit as proposed, and whether to also push the branch \
and its new commits to the remote afterwards. Stop once the answers arrive — the next turn \
executes them. Never open a pull request. That's Ship.";

const COMMIT_PROMPT_EXECUTE: &str = "Now execute the commit. If you have not yet \
reviewed the working tree, review it now with read-only git commands first. Stage and commit \
per the plan and the user's answers. Push only if the user approved a push; if they declined, \
or if no answer was recorded, do not push. Never open a pull request. That's Ship.";

const PLAN_PROMPT_SUFFIX: &str = "\n\nThis is a collaboration turn: you cannot \
write files and must not try. Read whatever you need, then ask every open question in a \
single structured question tool call, with concrete options, and draft the plan in the \
conversation for the user to react to. Do not write the plan document this turn — the next \
turn does that.";

const PLAN_PROMPT_WRITE: &str = "Now write the plan document exactly as \
/create_plan specifies — same path, same frontmatter, same structure — incorporating the \
answers above. You are the only agent in this session: there is no parent to hand a draft \
back to and no subagent to delegate the writing to, so create the file yourself with your \
own tools rather than printing the plan in the conversation. If the previous turn produced \
no draft, do the research now and write the plan anyway. Ask no further questions and \
implement nothing.";

const RESEARCH_PROMPT_SUFFIX: &str = "\n\nThis is a collaboration turn: you cannot \
write files and must not try. Explore whatever you need, then ask every open question in a \
single structured question tool call, with concrete options, and summarise what you found in \
the conversation for the user to react to. Do not write the research document this turn — the \
next turn does that.";

const RESEARCH_PROMPT_WRITE: &str = "Now write the research document exactly as \
/research_codebase specifies — same path, same frontmatter, same structure — incorporating the \
answers above. You are the only agent in this session: there is no parent to hand findings \
back to and no subagent to delegate the writing to, so create the file yourself with your own \
tools rather than printing the document in the conversation. If the previous turn produced no \
findings, do the research now and write the document anyway. Ask no further questions and \
change no code.";

fn orphan_matches(cmdline: &str, _session_id: &str) -> bool {
    cmdline
        .split_whitespace()
        .any(|token| token.ends_with("codex"))
        && cmdline.contains("app-server")
        && cmdline
            .split_whitespace()
            .any(|token| token == super::driver::GOALS_DISABLED_CONFIG)
}

fn normalize_effort(effort: &str, _model: Option<&str>) -> Option<String> {
    let effort = effort.trim();
    matches!(effort, "minimal" | "low" | "medium" | "high" | "xhigh").then(|| effort.to_string())
}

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
    hooks: super::hooks::HOOKS,
    orphan: OrphanCheck {
        matches: orphan_matches,
        needs_start_time: true,
    },
    prompts: StagePrompts {
        commit_default: COMMIT_PROMPT_PLAN,
        plan_suffix: Some(PLAN_PROMPT_SUFFIX),
        research_suffix: Some(RESEARCH_PROMPT_SUFFIX),
        commit_phase_two: Some(COMMIT_PROMPT_EXECUTE),
        plan_phase_two: Some(PLAN_PROMPT_WRITE),
        research_phase_two: Some(RESEARCH_PROMPT_WRITE),
        ..StagePrompts::PLAIN
    },
    slash: super::slash::SLASH,
    effort: normalize_effort,
    transcripts: None,
    tool_images: Some(super::tool_images::find),
    mode_in_place,
    stage_rules,
    shell_reading: ShellReading {
        may_be_cmd_on_windows: true,
        cannot_ask_provider: Some("Codex"),
        ..ShellReading::DEFAULT
    },
    terminal: super::terminal::TERMINAL,
};
