use std::path::Path;

use hyprlayer_models::agent::{PermissionMode, Stage};

use crate::contract::support::{OrphanCheck, StagePrompts, Support};
use crate::error::Result;
use crate::pipeline::COMMIT_PROMPT_NO_ASK_TOOL;

fn orphan_matches(_cmdline: &str, _session_id: &str) -> bool {
    false
}

fn normalize_effort(effort: &str, _model: Option<&str>) -> Option<String> {
    let effort = effort.trim();
    matches!(effort, "low" | "medium" | "high" | "xhigh" | "max").then(|| effort.into())
}

fn mode_in_place(
    _stage: Stage,
    _is_lead: bool,
    _from: PermissionMode,
    _to: PermissionMode,
) -> bool {
    false
}

fn stage_rules(_stage: Stage) -> &'static str {
    "Follows your OpenCode permission settings"
}

pub static SUPPORT: Support = Support {
    lead: super::lead::lead_support(),
    limits: super::permissions::limit_support,
    orphan: OrphanCheck {
        matches: orphan_matches,
        needs_start_time: false,
    },
    prompts: StagePrompts {
        implement_notes_in_prompt: true,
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

pub(crate) const UNSUPPORTED_OPENCODE_PROVIDER_IDS: &[&str] = &["github-copilot"];

pub fn opencode_provider_is_supported(provider: &str) -> bool {
    let provider = provider.trim().trim_end_matches('/');
    !UNSUPPORTED_OPENCODE_PROVIDER_IDS
        .iter()
        .any(|unsupported| provider.eq_ignore_ascii_case(unsupported))
}

pub fn opencode_model_is_supported(model: &str) -> bool {
    let model = model
        .strip_prefix("opencode:")
        .or_else(|| {
            model
                .get(.."opencode:".len())
                .filter(|prefix| prefix.eq_ignore_ascii_case("opencode:"))
                .map(|_| &model["opencode:".len()..])
        })
        .unwrap_or(model);
    let provider = model.split('/').next().unwrap_or(model);
    opencode_provider_is_supported(provider)
}

/// The `opencode_remove_github_copilot_default_v1` runtime migration: clears a
/// stale default-model pointer at a retired provider, run against the profile's
/// own `RuntimePaths.opencode_config_file` by `runtime::migrations`. Idempotent —
/// a config with no matching default is a no-op — so a rerun after a crash
/// between the config write and the ledger commit is always safe.
pub fn opencode_remove_github_copilot_default_v1(config_path: &Path) -> Result<bool> {
    let mut changed = false;
    for provider in UNSUPPORTED_OPENCODE_PROVIDER_IDS {
        if crate::opencode::config::clear_default_model_for_provider(config_path, provider)? {
            changed = true;
        }
    }
    Ok(changed)
}
